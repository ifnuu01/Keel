use crate::config::{MAX_WSL_MEMORY_GB, MIN_WSL_MEMORY_GB};
use crate::contracts::{AutoMemoryReclaimMode, KeelError, KeelResult, WslConfigUpdate};
use std::fmt::Write as _;
use std::fs::{self, File};
use std::io::Write;
use std::path::{Path, PathBuf};

/// Minimum and maximum allowed WSL2 memory allocation in `.wslconfig` (GiB).
pub const MIN_WSLCONFIG_MEMORY_GB: u32 = MIN_WSL_MEMORY_GB;
pub const MAX_WSLCONFIG_MEMORY_GB: u32 = MAX_WSL_MEMORY_GB;

/// Maximum allowed WSL2 swap size in `.wslconfig` (GiB). `0` disables swap.
pub const MAX_WSLCONFIG_SWAP_GB: u32 = 32;

/// Validate a `WslConfigUpdate` payload before writing `.wslconfig`.
pub fn validate_wsl_config_update(update: &WslConfigUpdate) -> KeelResult<WslConfigUpdate> {
    if update.memory_limit_gb < MIN_WSLCONFIG_MEMORY_GB
        || update.memory_limit_gb > MAX_WSLCONFIG_MEMORY_GB
    {
        return Err(KeelError::new(
            "WSLCONFIG_INVALID_MEMORY",
            format!(
                "WSL2 memory limit must be between {MIN_WSLCONFIG_MEMORY_GB} GB and {MAX_WSLCONFIG_MEMORY_GB} GB"
            ),
        ));
    }

    if update.swap_gb > MAX_WSLCONFIG_SWAP_GB {
        return Err(KeelError::new(
            "WSLCONFIG_INVALID_SWAP",
            format!("WSL2 swap size must be between 0 GB and {MAX_WSLCONFIG_SWAP_GB} GB"),
        ));
    }

    Ok(update.clone())
}

/// Parsed WSL2 `networkingMode` value from `%USERPROFILE%\.wslconfig`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum WslNetworkingMode {
    #[default]
    Nat,
    Mirrored,
    VirtioProxy,
    None,
    Other,
}

impl WslNetworkingMode {
    pub fn parse_wslconfig(raw: &str) -> Self {
        match raw.trim().to_ascii_lowercase().as_str() {
            "nat" => Self::Nat,
            "mirrored" => Self::Mirrored,
            "virtioproxy" => Self::VirtioProxy,
            "none" => Self::None,
            _ => Self::Other,
        }
    }
}

/// Networking snapshot extracted from `%USERPROFILE%\.wslconfig`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WslNetworkingInspection {
    pub networking_mode: WslNetworkingMode,
    pub raw_networking_mode: Option<String>,
    pub host_address_loopback: Option<bool>,
}

impl WslNetworkingInspection {
    pub const fn is_mirrored(&self) -> bool {
        matches!(self.networking_mode, WslNetworkingMode::Mirrored)
    }

    pub const fn mirrored_missing_loopback(&self) -> bool {
        self.is_mirrored() && !matches!(self.host_address_loopback, Some(true))
    }
}

/// Inspect `.wslconfig` text for `[wsl2] networkingMode` and `[experimental] hostAddressLoopback`.
///
/// Prefers `[experimental] hostAddressLoopback` over a misplaced `[wsl2]` entry.
pub fn inspect_wslconfig_networking(content: &str) -> WslNetworkingInspection {
    let mut networking_mode = WslNetworkingMode::Nat;
    let mut raw_networking_mode = None;
    let mut exp_loopback = None;
    let mut wsl2_loopback = None;

    let mut current_section = String::new();
    for raw_line in content.lines() {
        let trimmed = raw_line.trim();
        if trimmed.is_empty() || trimmed.starts_with('#') || trimmed.starts_with(';') {
            continue;
        }
        if let Some(section) = parse_section_header(trimmed) {
            current_section = section.to_ascii_lowercase();
            continue;
        }
        if current_section != "wsl2" && current_section != "experimental" {
            continue;
        }
        let Some((key, val)) = parse_key_value_clean(trimmed) else {
            continue;
        };

        match key.to_ascii_lowercase().as_str() {
            "networkingmode" if current_section == "wsl2" => {
                networking_mode = WslNetworkingMode::parse_wslconfig(&val);
                raw_networking_mode = Some(val);
            }
            "hostaddressloopback" if current_section == "experimental" => {
                if let Some(parsed) = parse_bool(&val) {
                    exp_loopback = Some(parsed);
                }
            }
            "hostaddressloopback" if current_section == "wsl2" => {
                if let Some(parsed) = parse_bool(&val) {
                    wsl2_loopback = Some(parsed);
                }
            }
            _ => {}
        }
    }

    WslNetworkingInspection {
        networking_mode,
        raw_networking_mode,
        host_address_loopback: exp_loopback.or(wsl2_loopback),
    }
}

/// Parse an existing `.wslconfig` file (if present) and extract managed values.
pub fn read_wsl_config(path: &Path) -> KeelResult<WslConfigUpdate> {
    let mut result = WslConfigUpdate::default();

    if !path.exists() {
        return Ok(result);
    }

    let content = fs::read_to_string(path).map_err(|err| {
        KeelError::with_detail(
            "WSLCONFIG_READ_FAILED",
            "Failed to read .wslconfig",
            err.to_string(),
        )
    })?;

    let mut current_section = String::new();
    let mut exp_host_address_loopback = None;
    let mut wsl2_host_address_loopback = None;

    for raw_line in content.lines() {
        let trimmed = raw_line.trim();
        if trimmed.is_empty() || trimmed.starts_with('#') || trimmed.starts_with(';') {
            continue;
        }
        if let Some(section) = parse_section_header(trimmed) {
            current_section = section.to_ascii_lowercase();
            continue;
        }
        if current_section != "wsl2" && current_section != "experimental" {
            continue;
        }
        let Some((key, val)) = parse_key_value_clean(trimmed) else {
            continue;
        };

        match key.to_ascii_lowercase().as_str() {
            "memory" if current_section == "wsl2" => {
                if let Some(gb) = parse_memory_gb(&val) {
                    result.memory_limit_gb = gb;
                }
            }
            "swap" if current_section == "wsl2" => {
                if let Some(gb) = parse_swap_gb(&val) {
                    result.swap_gb = gb;
                }
            }
            "automemoryreclaim" => {
                if let Some(mode) = AutoMemoryReclaimMode::parse_wslconfig(&val) {
                    result.auto_memory_reclaim = mode;
                }
            }
            "sparsevhd" => {
                if let Some(parsed) = parse_bool(&val) {
                    result.sparse_vhd = parsed;
                }
            }
            "dnstunneling" => {
                if let Some(parsed) = parse_bool(&val) {
                    result.dns_tunneling = parsed;
                }
            }
            "autoproxy" => {
                if let Some(parsed) = parse_bool(&val) {
                    result.auto_proxy = parsed;
                }
            }
            "guiapplications" if current_section == "wsl2" => {
                if let Some(parsed) = parse_bool(&val) {
                    result.gui_applications = parsed;
                }
            }
            "hostaddressloopback" if current_section == "experimental" => {
                if let Some(parsed) = parse_bool(&val) {
                    exp_host_address_loopback = Some(parsed);
                }
            }
            "hostaddressloopback" if current_section == "wsl2" => {
                if let Some(parsed) = parse_bool(&val) {
                    wsl2_host_address_loopback = Some(parsed);
                }
            }
            _ => {}
        }
    }

    result.host_address_loopback = exp_host_address_loopback.or(wsl2_host_address_loopback);
    Ok(result)
}

#[derive(Default)]
struct UpdatedKeys {
    memory: bool,
    swap: bool,
    reclaim: bool,
    sparse: bool,
    dns_tunneling: bool,
    auto_proxy: bool,
    gui_applications: bool,
    host_address_loopback: bool,
}

fn format_swap_value(swap_gb: u32) -> String {
    if swap_gb == 0 {
        String::from("0")
    } else {
        format!("{swap_gb}GB")
    }
}

fn format_bool_value(v: bool) -> &'static str {
    if v {
        "true"
    } else {
        "false"
    }
}

fn rewrite_assignment(parts: &AssignmentParts<'_>, value: &str) -> String {
    format!(
        "{}{}{}={}{}",
        parts.indent, parts.key, parts.before_eq, value, parts.trailing_comment
    )
}

fn find_section_insert_index(lines: &[String], target_section: &str) -> Option<usize> {
    let mut header_idx = None;
    let mut end_idx = lines.len();

    for (idx, line) in lines.iter().enumerate() {
        let trimmed = line.trim();
        let Some(section) = parse_section_header(trimmed) else {
            continue;
        };
        if header_idx.is_none() {
            if section.eq_ignore_ascii_case(target_section) {
                header_idx = Some(idx);
            }
        } else {
            end_idx = idx;
            break;
        }
    }

    header_idx?;
    while end_idx > 0 && lines[end_idx - 1].trim().is_empty() {
        end_idx -= 1;
    }
    Some(end_idx)
}

fn append_section_with_lines(lines: &mut Vec<String>, header: &str, entries: Vec<String>) {
    if entries.is_empty() {
        return;
    }
    if lines.last().is_some_and(|l| !l.trim().is_empty()) {
        lines.push(String::new());
    }
    lines.push(header.to_string());
    lines.extend(entries);
}

/// Non-destructively merge Keel's managed WSL2 settings into an arbitrary `.wslconfig` text.
///
/// Places `[wsl2]` settings (`memory`, `swap`, `dnsTunneling`, `autoProxy`, `guiApplications`) in `[wsl2]`
/// and experimental keys (`autoMemoryReclaim`, `sparseVhd`, `hostAddressLoopback`) in `[experimental]`,
/// migrating misplaced `[wsl2]` occurrences of those experimental keys into `[experimental]` cleanly.
/// Never modifies or injects `networkingMode`. When `networkingMode=mirrored` is active and
/// `hostAddressLoopback` is unset in both `existing` and `update`, enables `hostAddressLoopback=true`.
/// Preserves line endings, comments (`#`/`;`), blank lines, unrelated keys, and custom sections.
/// Idempotent: running twice produces byte-for-byte identical output with zero duplicate keys.
pub fn merge_wslconfig_content(existing: &str, update: &WslConfigUpdate) -> String {
    let line_ending = detect_line_ending(existing);
    let memory_val = format!("{}GB", update.memory_limit_gb);
    let swap_val = format_swap_value(update.swap_gb);
    let reclaim_val = update.auto_memory_reclaim.as_wslconfig_str();
    let sparse_val = format_bool_value(update.sparse_vhd);
    let dns_val = format_bool_value(update.dns_tunneling);
    let proxy_val = format_bool_value(update.auto_proxy);
    let gui_val = format_bool_value(update.gui_applications);

    let existing_net = inspect_wslconfig_networking(existing);
    let effective_host_address_loopback = if let Some(explicit) = update.host_address_loopback {
        Some(explicit)
    } else if existing_net.is_mirrored() && existing_net.host_address_loopback.is_none() {
        Some(true)
    } else {
        existing_net.host_address_loopback
    };

    if existing.trim().is_empty() {
        let mut content = format!(
            "[wsl2]{line_ending}memory={memory_val}{line_ending}swap={swap_val}{line_ending}dnsTunneling={dns_val}{line_ending}autoProxy={proxy_val}{line_ending}guiApplications={gui_val}{line_ending}{line_ending}[experimental]{line_ending}autoMemoryReclaim={reclaim_val}{line_ending}sparseVhd={sparse_val}{line_ending}"
        );
        if let Some(loopback) = effective_host_address_loopback {
            let loopback_val = format_bool_value(loopback);
            let _ = write!(content, "hostAddressLoopback={loopback_val}{line_ending}");
        }
        return content;
    }

    let raw_lines: Vec<String> = {
        let mut split: Vec<String> = existing
            .split('\n')
            .map(|l| l.strip_suffix('\r').unwrap_or(l).to_string())
            .collect();
        if existing.ends_with('\n') && split.last().is_some_and(String::is_empty) {
            split.pop();
        }
        split
    };

    let mut current_section = String::new();
    let mut seen = UpdatedKeys::default();
    let mut lines: Vec<String> = Vec::with_capacity(raw_lines.len() + 9);

    for mut line in raw_lines {
        let trimmed = line.trim();
        if trimmed.is_empty() || trimmed.starts_with('#') || trimmed.starts_with(';') {
            lines.push(line);
            continue;
        }
        if let Some(section) = parse_section_header(trimmed) {
            current_section = section.to_ascii_lowercase();
            lines.push(line);
            continue;
        }
        if current_section != "wsl2" && current_section != "experimental" {
            lines.push(line);
            continue;
        }
        let Some(parts) = split_assignment_preserving_trivia(&line) else {
            lines.push(line);
            continue;
        };

        let key_lower = parts.key.to_ascii_lowercase();
        // Migrate autoMemoryReclaim / sparseVhd / hostAddressLoopback out of [wsl2] into
        // [experimental] so newer WSL builds do not emit "Unknown key 'wsl2.<key>'" and ignore them.
        if current_section == "wsl2"
            && (key_lower == "automemoryreclaim"
                || key_lower == "sparsevhd"
                || key_lower == "hostaddressloopback")
        {
            continue;
        }

        match key_lower.as_str() {
            "memory" if current_section == "wsl2" && !seen.memory => {
                line = rewrite_assignment(&parts, &memory_val);
                seen.memory = true;
            }
            "swap" if current_section == "wsl2" && !seen.swap => {
                line = rewrite_assignment(&parts, &swap_val);
                seen.swap = true;
            }
            "guiapplications" if current_section == "wsl2" && !seen.gui_applications => {
                line = rewrite_assignment(&parts, gui_val);
                seen.gui_applications = true;
            }
            "automemoryreclaim" if current_section == "experimental" && !seen.reclaim => {
                line = rewrite_assignment(&parts, reclaim_val);
                seen.reclaim = true;
            }
            "sparsevhd" if current_section == "experimental" && !seen.sparse => {
                line = rewrite_assignment(&parts, sparse_val);
                seen.sparse = true;
            }
            "hostaddressloopback"
                if current_section == "experimental" && !seen.host_address_loopback =>
            {
                if let Some(loopback) = effective_host_address_loopback {
                    line = rewrite_assignment(&parts, format_bool_value(loopback));
                }
                seen.host_address_loopback = true;
            }
            "dnstunneling" if !seen.dns_tunneling => {
                line = rewrite_assignment(&parts, dns_val);
                seen.dns_tunneling = true;
            }
            "autoproxy" if !seen.auto_proxy => {
                line = rewrite_assignment(&parts, proxy_val);
                seen.auto_proxy = true;
            }
            _ => {}
        }

        lines.push(line);
    }

    let mut missing_wsl2 = Vec::new();
    if !seen.memory {
        missing_wsl2.push(format!("memory={memory_val}"));
    }
    if !seen.swap {
        missing_wsl2.push(format!("swap={swap_val}"));
    }
    if !seen.dns_tunneling {
        missing_wsl2.push(format!("dnsTunneling={dns_val}"));
    }
    if !seen.auto_proxy {
        missing_wsl2.push(format!("autoProxy={proxy_val}"));
    }
    if !seen.gui_applications {
        missing_wsl2.push(format!("guiApplications={gui_val}"));
    }

    if !missing_wsl2.is_empty() {
        if let Some(insert_idx) = find_section_insert_index(&lines, "wsl2") {
            for (offset, new_line) in missing_wsl2.into_iter().enumerate() {
                lines.insert(insert_idx + offset, new_line);
            }
        } else {
            append_section_with_lines(&mut lines, "[wsl2]", missing_wsl2);
        }
    }

    let mut missing_experimental = Vec::new();
    if !seen.reclaim {
        missing_experimental.push(format!("autoMemoryReclaim={reclaim_val}"));
    }
    if !seen.sparse {
        missing_experimental.push(format!("sparseVhd={sparse_val}"));
    }
    if !seen.host_address_loopback {
        if let Some(loopback) = effective_host_address_loopback {
            missing_experimental.push(format!(
                "hostAddressLoopback={}",
                format_bool_value(loopback)
            ));
        }
    }

    if !missing_experimental.is_empty() {
        if let Some(insert_idx) = find_section_insert_index(&lines, "experimental") {
            for (offset, new_line) in missing_experimental.into_iter().enumerate() {
                lines.insert(insert_idx + offset, new_line);
            }
        } else {
            append_section_with_lines(&mut lines, "[experimental]", missing_experimental);
        }
    }

    let mut output = lines.join(line_ending);
    output.push_str(line_ending);
    output
}

/// Enable `[experimental] hostAddressLoopback=true` atomically without altering other settings.
pub fn enable_mirrored_host_address_loopback(path: &Path) -> KeelResult<String> {
    let mut current = read_wsl_config(path)?;
    current.host_address_loopback = Some(true);
    merge_wslconfig_file(path, &current)
}

/// Atomically merge and write `%USERPROFILE%\.wslconfig` using a temporary sibling file + rename.
pub fn merge_wslconfig_file(path: &Path, update: &WslConfigUpdate) -> KeelResult<String> {
    let validated = validate_wsl_config_update(update)?;

    if let Some(parent) = path.parent() {
        if !parent.as_os_str().is_empty() && !parent.exists() {
            fs::create_dir_all(parent).map_err(|err| {
                KeelError::with_detail(
                    "WSLCONFIG_DIR_CREATE_FAILED",
                    "Failed to create parent directory for .wslconfig",
                    err.to_string(),
                )
            })?;
        }
    }

    let existing = if path.exists() {
        fs::read_to_string(path).map_err(|err| {
            KeelError::with_detail(
                "WSLCONFIG_READ_FAILED",
                "Failed to read existing .wslconfig",
                err.to_string(),
            )
        })?
    } else {
        String::new()
    };

    let merged = merge_wslconfig_content(&existing, &validated);
    atomic_write_text(path, &merged)?;
    Ok(merged)
}

/// Write text atomically to `path` via `<filename>.<pid>.tmp` -> `sync_all` -> `rename`.
pub fn atomic_write_text(path: &Path, content: &str) -> KeelResult<()> {
    let tmp_path = build_temp_sibling_path(path);

    let write_res = (|| -> std::io::Result<()> {
        let mut file = File::create(&tmp_path)?;
        file.write_all(content.as_bytes())?;
        file.sync_all()?;
        Ok(())
    })();

    if let Err(err) = write_res {
        let _ = fs::remove_file(&tmp_path);
        return Err(KeelError::with_detail(
            "WSLCONFIG_TMP_WRITE_FAILED",
            "Failed to write temporary .wslconfig file",
            err.to_string(),
        ));
    }

    if let Err(err) = fs::rename(&tmp_path, path) {
        let _ = fs::remove_file(&tmp_path);
        return Err(KeelError::with_detail(
            "WSLCONFIG_ATOMIC_RENAME_FAILED",
            "Failed to atomically replace .wslconfig",
            err.to_string(),
        ));
    }

    Ok(())
}

fn build_temp_sibling_path(path: &Path) -> PathBuf {
    let file_name = path.file_name().map_or_else(
        || String::from(".wslconfig"),
        |n| n.to_string_lossy().to_string(),
    );
    let pid = std::process::id();
    let tmp_name = format!("{file_name}.{pid}.tmp");
    match path.parent() {
        Some(parent) => parent.join(tmp_name),
        None => PathBuf::from(tmp_name),
    }
}

fn detect_line_ending(content: &str) -> &'static str {
    if content.contains("\r\n") {
        "\r\n"
    } else if content.contains('\n') {
        "\n"
    } else if cfg!(windows) {
        "\r\n"
    } else {
        "\n"
    }
}

fn parse_section_header(trimmed: &str) -> Option<&str> {
    if !trimmed.starts_with('[') {
        return None;
    }
    let close_idx = trimmed.find(']')?;
    let name = trimmed[1..close_idx].trim();
    if name.is_empty() {
        return None;
    }
    let rest = trimmed[close_idx + 1..].trim();
    if rest.is_empty() || rest.starts_with('#') || rest.starts_with(';') {
        Some(name)
    } else {
        None
    }
}

fn parse_key_value_clean(trimmed: &str) -> Option<(String, String)> {
    let (k, raw_v) = trimmed.split_once('=')?;
    let key = k.trim();
    if key.is_empty() {
        return None;
    }
    let val = strip_inline_comment(raw_v).trim();
    Some((key.to_string(), val.to_string()))
}

fn strip_inline_comment(val: &str) -> &str {
    for (idx, ch) in val.char_indices() {
        if ch == '#' || ch == ';' {
            return &val[..idx];
        }
    }
    val
}

struct AssignmentParts<'a> {
    indent: &'a str,
    key: &'a str,
    before_eq: &'a str,
    trailing_comment: &'a str,
}

fn split_assignment_preserving_trivia(line: &str) -> Option<AssignmentParts<'_>> {
    let eq_idx = line.find('=')?;
    let left = &line[..eq_idx];
    let right = &line[eq_idx + 1..];

    let indent_len = left.len() - left.trim_start().len();
    let indent = &left[..indent_len];
    let key_and_ws = &left[indent_len..];
    let key = key_and_ws.trim_end();
    if key.is_empty() {
        return None;
    }
    let before_eq = &key_and_ws[key.len()..];
    let trailing_comment = find_trailing_comment(right);

    Some(AssignmentParts {
        indent,
        key,
        before_eq,
        trailing_comment,
    })
}

fn find_trailing_comment(right: &str) -> &str {
    for (idx, ch) in right.char_indices() {
        if ch == '#' || ch == ';' {
            let prefix = &right[..idx];
            let trimmed_len = prefix.trim_end().len();
            return &right[trimmed_len..];
        }
    }
    ""
}

fn parse_memory_gb(val: &str) -> Option<u32> {
    let upper = val.trim().to_ascii_uppercase();
    if let Some(gb_str) = upper.strip_suffix("GB").or_else(|| upper.strip_suffix('G')) {
        return gb_str.trim().parse::<u32>().ok();
    }
    if let Some(mb_str) = upper.strip_suffix("MB").or_else(|| upper.strip_suffix('M')) {
        if let Ok(mb) = mb_str.trim().parse::<u32>() {
            return Some((mb / 1024).max(1));
        }
    }
    None
}

fn parse_swap_gb(val: &str) -> Option<u32> {
    let trimmed = val.trim();
    if trimmed == "0" || trimmed.eq_ignore_ascii_case("0b") || trimmed.eq_ignore_ascii_case("0gb") {
        return Some(0);
    }
    parse_memory_gb(trimmed)
}

fn parse_bool(val: &str) -> Option<bool> {
    match val.trim().to_ascii_lowercase().as_str() {
        "true" | "1" | "yes" => Some(true),
        "false" | "0" | "no" => Some(false),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::{SystemTime, UNIX_EPOCH};

    fn sample_update(gb: u32) -> WslConfigUpdate {
        WslConfigUpdate {
            memory_limit_gb: gb,
            swap_gb: 2,
            auto_memory_reclaim: AutoMemoryReclaimMode::Gradual,
            sparse_vhd: true,
            dns_tunneling: true,
            auto_proxy: true,
            gui_applications: false,
            host_address_loopback: None,
        }
    }

    fn unique_temp_dir(label: &str) -> PathBuf {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_or(0, |d| d.as_nanos());
        std::env::temp_dir().join(format!("keel_wsl_test_{label}_{nanos}"))
    }

    #[test]
    fn merge_empty_file_creates_clean_wsl2_and_experimental_sections() {
        let merged = merge_wslconfig_content("", &sample_update(4));
        assert!(merged.contains("[wsl2]"));
        assert!(merged.contains("[experimental]"));
        assert!(merged.contains("memory=4GB"));
        assert!(merged.contains("swap=2GB"));
        assert!(merged.contains("dnsTunneling=true"));
        assert!(merged.contains("autoProxy=true"));
        assert!(merged.contains("guiApplications=false"));
        assert!(merged.contains("autoMemoryReclaim=gradual"));
        assert!(merged.contains("sparseVhd=true"));
        let wsl2_pos = merged.find("[wsl2]").expect("wsl2 header");
        let exp_pos = merged.find("[experimental]").expect("experimental header");
        assert!(merged.find("autoMemoryReclaim=").expect("reclaim") > exp_pos);
        assert!(merged.find("sparseVhd=").expect("sparse") > exp_pos);
        assert!(merged.find("guiApplications=").expect("gui") > wsl2_pos);
        assert!(merged.find("guiApplications=").expect("gui") < exp_pos);
    }

    #[test]
    fn merge_preserves_comments_unrelated_keys_and_is_idempotent() {
        let fixture = "\
# Global WSL settings
[wsl2]
processors=6
networkingMode=mirrored
memory=2GB # old limit
localhostForwarding=true

[custom]
myKey=keepMe ; important
";
        let update = WslConfigUpdate {
            memory_limit_gb: 6,
            swap_gb: 4,
            auto_memory_reclaim: AutoMemoryReclaimMode::DropCache,
            sparse_vhd: true,
            dns_tunneling: true,
            auto_proxy: false,
            gui_applications: false,
            host_address_loopback: None,
        };
        let first = merge_wslconfig_content(fixture, &update);
        let second = merge_wslconfig_content(&first, &update);
        assert_eq!(first, second, "merge must be strictly idempotent");
        assert!(!first.contains("\r\n"), "should preserve LF line endings");
        assert!(first.contains("# Global WSL settings\n"));
        assert!(first.contains("processors=6\n"));
        assert!(first.contains("memory=6GB # old limit\n"));
        assert!(first.contains("swap=4GB\n"));
        assert!(first.contains("guiApplications=false\n"));
        assert!(first.contains(
            "[experimental]\nautoMemoryReclaim=dropcache\nsparseVhd=true\nhostAddressLoopback=true\n"
        ));
        assert!(first.contains("networkingMode=mirrored\n"));
        assert!(first.contains("dnsTunneling=true\n"));
        assert!(first.contains("autoProxy=false\n"));
        assert!(first.contains("[custom]\nmyKey=keepMe ; important\n"));
    }

    #[test]
    fn merge_migrates_misplaced_experimental_keys_out_of_wsl2_section() {
        let fixture = "\
[wsl2]
memory=6GB
swap=4GB
networkingMode=mirrored
autoMemoryReclaim=gradual
sparseVhd=true
dnsTunneling=true
autoProxy=true
";
        let update = WslConfigUpdate {
            memory_limit_gb: 6,
            swap_gb: 4,
            auto_memory_reclaim: AutoMemoryReclaimMode::Gradual,
            sparse_vhd: true,
            dns_tunneling: true,
            auto_proxy: true,
            gui_applications: false,
            host_address_loopback: None,
        };
        let merged = merge_wslconfig_content(fixture, &update);
        let merged_twice = merge_wslconfig_content(&merged, &update);
        assert_eq!(merged, merged_twice);
        assert_eq!(merged.matches("autoMemoryReclaim").count(), 1);
        assert_eq!(merged.matches("sparseVhd").count(), 1);
        assert!(merged.contains("networkingMode=mirrored"));
        assert!(merged.contains("guiApplications=false"));
        let exp_pos = merged.find("[experimental]").expect("experimental section");
        assert!(merged.find("autoMemoryReclaim=gradual").expect("reclaim") > exp_pos);
        assert!(merged.find("sparseVhd=true").expect("sparse") > exp_pos);
    }

    #[test]
    fn merge_preserves_crlf_and_updates_experimental_in_place() {
        let fixture = "[WSL2]\r\nMemory=8GB\r\nprocessors=4\r\n\r\n[experimental]\r\nautoMemoryReclaim=disabled\r\nsparseVhd=false ; user disabled\r\ndnsTunneling=false\r\n";
        let merged = merge_wslconfig_content(fixture, &sample_update(4));
        let merged_twice = merge_wslconfig_content(&merged, &sample_update(4));

        assert_eq!(merged, merged_twice);
        assert!(merged.contains("\r\n"), "should preserve CRLF line endings");
        assert!(merged.contains("Memory=4GB\r\n"));
        assert!(merged.contains("swap=2GB\r\n"));
        assert!(merged.contains("guiApplications=false\r\n"));
        assert!(merged.contains("autoMemoryReclaim=gradual\r\n"));
        assert!(merged.contains("sparseVhd=true ; user disabled\r\n"));
        assert!(merged.contains("dnsTunneling=true\r\n"));
        assert_eq!(merged.matches("sparseVhd").count(), 1);
        assert_eq!(merged.matches("autoMemoryReclaim").count(), 1);
        assert_eq!(merged.matches("dnsTunneling").count(), 1);
        assert_eq!(merged.matches("guiApplications").count(), 1);
    }

    #[test]
    fn atomic_file_merge_round_trip_with_spaces_and_unicode_path() {
        let dir = unique_temp_dir("üñîçødê dir");
        let cfg_path = dir.join(".wslconfig");
        let update = WslConfigUpdate {
            memory_limit_gb: 6,
            swap_gb: 0,
            auto_memory_reclaim: AutoMemoryReclaimMode::DropCache,
            sparse_vhd: true,
            dns_tunneling: false,
            auto_proxy: true,
            gui_applications: false,
            host_address_loopback: None,
        };

        let merged = merge_wslconfig_file(&cfg_path, &update).expect("atomic merge");
        assert!(merged.contains("memory=6GB"));
        assert!(merged.contains("swap=0"));

        let read_back = read_wsl_config(&cfg_path).expect("read back .wslconfig");
        assert_eq!(read_back, update);

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn validation_rejects_out_of_bounds_memory_and_swap_but_allows_zero_swap() {
        let bad_mem = WslConfigUpdate {
            memory_limit_gb: 0,
            ..WslConfigUpdate::default()
        };
        assert!(validate_wsl_config_update(&bad_mem).is_err());

        let bad_swap = WslConfigUpdate {
            swap_gb: 33,
            ..WslConfigUpdate::default()
        };
        assert!(validate_wsl_config_update(&bad_swap).is_err());

        let zero_swap = WslConfigUpdate {
            swap_gb: 0,
            ..WslConfigUpdate::default()
        };
        assert!(validate_wsl_config_update(&zero_swap).is_ok());

        let max_swap = WslConfigUpdate {
            swap_gb: 32,
            ..WslConfigUpdate::default()
        };
        assert!(validate_wsl_config_update(&max_swap).is_ok());
    }

    #[test]
    fn read_wsl_config_defaults_gui_false_and_preserves_explicit_true() {
        let dir = unique_temp_dir("gui_apps_preserve");
        let _ = fs::create_dir_all(&dir);
        let cfg_path = dir.join(".wslconfig");

        // Missing file -> headless default (gui_applications = false)
        let missing = read_wsl_config(&cfg_path).expect("missing wslconfig");
        assert!(!missing.gui_applications);

        // Explicit guiApplications=true in existing file must be preserved
        fs::write(&cfg_path, "[wsl2]\nmemory=6GB\nguiApplications=true\n").expect("write");
        let parsed = read_wsl_config(&cfg_path).expect("read explicit true");
        assert_eq!(parsed.memory_limit_gb, 6);
        assert!(parsed.gui_applications);

        // Existing file without guiApplications key keeps headless default false
        fs::write(&cfg_path, "[wsl2]\nmemory=4GB\n").expect("write without gui key");
        let parsed_absent = read_wsl_config(&cfg_path).expect("read without gui key");
        assert!(!parsed_absent.gui_applications);

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn inspect_wslconfig_networking_handles_mirrored_nat_comments_and_casing() {
        let mirrored = "\
[WSL2]
NetworkingMode = Mirrored # user preference
";
        let net = inspect_wslconfig_networking(mirrored);
        assert_eq!(net.networking_mode, WslNetworkingMode::Mirrored);
        assert_eq!(net.raw_networking_mode.as_deref(), Some("Mirrored"));
        assert_eq!(net.host_address_loopback, None);
        assert!(net.is_mirrored());
        assert!(net.mirrored_missing_loopback());

        let with_loopback =
            "[wsl2]\nnetworkingMode=mirrored\n[experimental]\nhostAddressLoopback=true ; enabled\n";
        let ok = inspect_wslconfig_networking(with_loopback);
        assert!(ok.is_mirrored());
        assert_eq!(ok.host_address_loopback, Some(true));
        assert!(!ok.mirrored_missing_loopback());

        let nat = "[wsl2]\nnetworkingMode=nat\n";
        let nat_net = inspect_wslconfig_networking(nat);
        assert_eq!(nat_net.networking_mode, WslNetworkingMode::Nat);
        assert!(!nat_net.is_mirrored());
        assert!(!nat_net.mirrored_missing_loopback());

        let misplaced = "[wsl2]\nnetworkingMode=mirrored\nhostAddressLoopback=true\n";
        let misplaced_net = inspect_wslconfig_networking(misplaced);
        assert_eq!(misplaced_net.host_address_loopback, Some(true));
    }

    #[test]
    fn merge_migrates_host_address_loopback_and_preserves_explicit_false() {
        let fixture = "\
[wsl2]
networkingMode=mirrored
memory=6GB
hostAddressLoopback=false
";
        let first = merge_wslconfig_content(fixture, &sample_update(6));
        let second = merge_wslconfig_content(&first, &sample_update(6));
        assert_eq!(first, second);
        assert_eq!(first.matches("hostAddressLoopback").count(), 1);
        assert!(first.contains("networkingMode=mirrored"));
        let exp_pos = first.find("[experimental]").expect("experimental header");
        let lb_pos = first
            .find("hostAddressLoopback=false")
            .expect("explicit false preserved");
        assert!(lb_pos > exp_pos);

        let enabled = merge_wslconfig_content(
            &first,
            &WslConfigUpdate {
                host_address_loopback: Some(true),
                ..sample_update(6)
            },
        );
        assert_eq!(enabled.matches("hostAddressLoopback").count(), 1);
        assert!(enabled.contains("hostAddressLoopback=true"));
    }

    #[test]
    fn enable_mirrored_host_address_loopback_updates_file_atomically() {
        let dir = unique_temp_dir("mirrored_loopback_enable");
        let _ = fs::create_dir_all(&dir);
        let cfg_path = dir.join(".wslconfig");
        fs::write(
            &cfg_path,
            "[wsl2]\nmemory=6GB\nnetworkingMode=mirrored\n\n[experimental]\nhostAddressLoopback=false\n",
        )
        .expect("seed .wslconfig");

        let updated =
            enable_mirrored_host_address_loopback(&cfg_path).expect("enable loopback helper");
        assert!(updated.contains("networkingMode=mirrored"));
        assert!(updated.contains("hostAddressLoopback=true"));

        let read_back = read_wsl_config(&cfg_path).expect("read updated");
        assert_eq!(read_back.memory_limit_gb, 6);
        assert_eq!(read_back.host_address_loopback, Some(true));

        let _ = fs::remove_dir_all(&dir);
    }
}
