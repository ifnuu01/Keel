use super::{BuildCachePruneResult, BuildImageSpec, BuildProgressEvent};
use crate::contracts::{
    BuildKitCacheEntry, BuildRecord, BuildStatus, BuildStep, KeelError, KeelResult,
};
use crate::docker::client::{map_bollard_error, DockerClient};
use crate::docker::registry_auth::{
    is_registry_unauthorized_message, map_registry_unauthorized_error, RegistryAuthManager,
};
use bollard::image::BuildImageOptions;
use bollard::models::{BuildCache, BuildPruneResponse};
use futures_util::StreamExt;
use std::collections::VecDeque;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};
use tokio_util::sync::CancellationToken;
use tracing::info;
use uuid::Uuid;

/// Hard cap on total build context size packaged into memory (512 MiB).
pub const MAX_BUILD_CONTEXT_BYTES: u64 = 512 * 1024 * 1024;
/// Maximum number of log lines retained per build in memory (bounded 1,000-line ring).
pub const MAX_BUILD_LOG_LINES: usize = 1_000;

/// Parsed `.dockerignore` rule.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DockerIgnoreRule {
    pub pattern: String,
    pub negated: bool,
}

/// Parses `.dockerignore` content into ordered rules.
pub fn parse_dockerignore(content: &str) -> Vec<DockerIgnoreRule> {
    let mut rules = Vec::new();
    for raw_line in content.lines() {
        let trimmed = raw_line.trim();
        if trimmed.is_empty() || trimmed.starts_with('#') {
            continue;
        }
        let (negated, pattern_raw) = if let Some(rest) = trimmed.strip_prefix('!') {
            (true, rest.trim())
        } else {
            (false, trimmed)
        };
        let normalized = pattern_raw
            .replace('\\', "/")
            .trim_start_matches("./")
            .trim_matches('/')
            .to_string();
        if !normalized.is_empty() {
            rules.push(DockerIgnoreRule {
                pattern: normalized,
                negated,
            });
        }
    }
    rules
}

/// Evaluates whether a relative forward-slash path (e.g. `node_modules/pkg/index.js`)
/// is excluded by parsed `.dockerignore` rules.
pub fn is_path_ignored(rel_path: &str, rules: &[DockerIgnoreRule]) -> bool {
    let normalized = rel_path.replace('\\', "/");
    let normalized = normalized.trim_start_matches("./").trim_matches('/');
    if normalized.is_empty() {
        return false;
    }

    let mut ignored = false;
    for rule in rules {
        if dockerignore_rule_matches(&rule.pattern, normalized) {
            ignored = !rule.negated;
        }
    }
    ignored
}

fn dockerignore_rule_matches(pattern: &str, path: &str) -> bool {
    // Direct exact match or directory prefix match (e.g. `node_modules` matches `node_modules/foo`)
    if path == pattern || path.starts_with(&format!("{pattern}/")) {
        return true;
    }

    // Match against full relative path with glob
    if wildcard_match(pattern, path) {
        return true;
    }

    // If pattern has no '/', also match against any path segment / basename (e.g. `*.log`, `target`)
    if !pattern.contains('/') {
        for segment in path.split('/') {
            if wildcard_match(pattern, segment) {
                return true;
            }
        }
    }

    // Handle `dir/**` patterns
    if let Some(prefix) = pattern.strip_suffix("/**") {
        if path == prefix || path.starts_with(&format!("{prefix}/")) {
            return true;
        }
    }

    false
}

/// Simple iterative glob matcher supporting `*`, `**`, and `?` without regex dependencies.
fn wildcard_match(pattern: &str, text: &str) -> bool {
    let p: Vec<char> = pattern.chars().collect();
    let t: Vec<char> = text.chars().collect();
    let (mut pi, mut ti) = (0usize, 0usize);
    let mut star_idx: Option<usize> = None;
    let mut match_idx: usize = 0;

    while ti < t.len() {
        if pi < p.len() && (p[pi] == '?' || p[pi] == t[ti]) {
            pi += 1;
            ti += 1;
        } else if pi < p.len() && p[pi] == '*' {
            star_idx = Some(pi);
            match_idx = ti;
            pi += 1;
        } else if let Some(si) = star_idx {
            pi = si + 1;
            match_idx += 1;
            ti = match_idx;
        } else {
            return false;
        }
    }

    while pi < p.len() && p[pi] == '*' {
        pi += 1;
    }

    pi == p.len()
}

fn is_unc_or_device_path(raw: &str) -> bool {
    let trimmed = raw.trim();
    if trimmed.contains('\0') {
        return true;
    }
    if trimmed.starts_with(r"\??\") || trimmed.starts_with("/??/") {
        return true;
    }
    matches!(trimmed.as_bytes(), [b'\\' | b'/', b'\\' | b'/', ..])
}

fn validate_dockerfile_rel(dockerfile_rel: &str) -> KeelResult<String> {
    let trimmed = dockerfile_rel.trim();
    if is_unc_or_device_path(trimmed) {
        return Err(KeelError::new(
            "DOCKERFILE_OUTSIDE_CONTEXT",
            "UNC, Windows device, and NUL paths are not allowed for Dockerfile path.",
        ));
    }

    let replaced = trimmed.replace('\\', "/");
    if replaced.starts_with('/') || Path::new(trimmed).is_absolute() {
        return Err(KeelError::new(
            "DOCKERFILE_OUTSIDE_CONTEXT",
            "Dockerfile path must be relative to the build context directory.",
        ));
    }

    let mut depth = 0usize;
    let mut clean_segments = Vec::new();
    for seg in replaced.split('/') {
        if seg.is_empty() || seg == "." {
            continue;
        }
        if seg.contains(':') {
            return Err(KeelError::new(
                "DOCKERFILE_OUTSIDE_CONTEXT",
                "Dockerfile path cannot contain Windows drive prefixes.",
            ));
        }
        if seg == ".." {
            if depth == 0 {
                return Err(KeelError::new(
                    "DOCKERFILE_OUTSIDE_CONTEXT",
                    "Dockerfile path escapes the build context directory.",
                ));
            }
            depth -= 1;
            clean_segments.pop();
        } else {
            depth += 1;
            clean_segments.push(seg);
        }
    }

    if clean_segments.is_empty() {
        Ok("Dockerfile".to_string())
    } else {
        Ok(clean_segments.join("/"))
    }
}

/// Packages a build context directory into an in-memory tar archive while respecting `.dockerignore`
/// and enforcing the 512 MiB context size cap.
/// Validates that the context directory and target Dockerfile exist before archiving.
pub fn build_context_tar(
    context_dir: &Path,
    dockerfile_rel: &str,
) -> KeelResult<(Vec<u8>, Vec<String>)> {
    build_context_tar_with_limit(context_dir, dockerfile_rel, MAX_BUILD_CONTEXT_BYTES)
}

pub(crate) fn build_context_tar_with_limit(
    context_dir: &Path,
    dockerfile_rel: &str,
    max_bytes: u64,
) -> KeelResult<(Vec<u8>, Vec<String>)> {
    let context_str = context_dir.to_string_lossy();
    if is_unc_or_device_path(&context_str) {
        return Err(KeelError::new(
            "BUILD_CONTEXT_INVALID_PATH",
            "UNC and Windows device paths are not allowed for build context directories.",
        ));
    }
    if !context_dir.exists() || !context_dir.is_dir() {
        return Err(KeelError::new(
            "BUILD_CONTEXT_NOT_FOUND",
            format!(
                "Build context directory not found at '{}'.",
                context_dir.display()
            ),
        ));
    }

    let canonical_context = context_dir.canonicalize().map_err(|err| {
        KeelError::with_detail(
            "BUILD_CONTEXT_READ_FAILED",
            format!(
                "Failed to canonicalize build context directory '{}'.",
                context_dir.display()
            ),
            err.to_string(),
        )
    })?;

    let dockerfile_name = validate_dockerfile_rel(dockerfile_rel)?;
    let dockerfile_abs = canonical_context.join(&dockerfile_name);
    if !dockerfile_abs.exists() {
        return Err(KeelError::new(
            "DOCKERFILE_NOT_FOUND",
            format!("Dockerfile not found at '{}'.", dockerfile_abs.display()),
        ));
    }

    let canonical_dockerfile = dockerfile_abs.canonicalize().map_err(|_| {
        KeelError::new(
            "DOCKERFILE_NOT_FOUND",
            format!("Dockerfile not found at '{}'.", dockerfile_abs.display()),
        )
    })?;
    if !canonical_dockerfile.starts_with(&canonical_context) {
        return Err(KeelError::new(
            "DOCKERFILE_OUTSIDE_CONTEXT",
            "Dockerfile path escapes the build context directory.",
        ));
    }
    if !canonical_dockerfile.is_file() {
        return Err(KeelError::new(
            "DOCKERFILE_NOT_FOUND",
            format!("Dockerfile not found at '{}'.", dockerfile_abs.display()),
        ));
    }

    let resolved_dockerfile_rel = canonical_dockerfile
        .strip_prefix(&canonical_context)
        .map_err(|_| {
            KeelError::new(
                "DOCKERFILE_OUTSIDE_CONTEXT",
                "Dockerfile path escapes the build context directory.",
            )
        })?
        .to_string_lossy()
        .replace('\\', "/");

    let dockerignore_path = canonical_context.join(".dockerignore");
    let rules = if dockerignore_path.is_file() {
        let raw = std::fs::read_to_string(&dockerignore_path).map_err(|err| {
            KeelError::with_detail(
                "DOCKERIGNORE_READ_FAILED",
                "Failed to read .dockerignore in build context",
                err.to_string(),
            )
        })?;
        parse_dockerignore(&raw)
    } else {
        Vec::new()
    };

    let mut archive_bytes = Vec::new();
    let mut included_paths = Vec::new();
    let mut total_bytes = 0u64;
    {
        let mut builder = tar::Builder::new(&mut archive_bytes);
        append_dir_filtered(
            &canonical_context,
            &canonical_context,
            &rules,
            &resolved_dockerfile_rel,
            &mut builder,
            &mut included_paths,
            &mut total_bytes,
            max_bytes,
        )?;
        builder.finish().map_err(|err| {
            KeelError::with_detail(
                "BUILD_CONTEXT_TAR_FAILED",
                "Failed to finalize tar build context archive",
                err.to_string(),
            )
        })?;
    }

    if u64::try_from(archive_bytes.len()).unwrap_or(u64::MAX) > max_bytes {
        return Err(context_too_large_error(
            "tar archive",
            max_bytes,
            archive_bytes.len() as u64,
        ));
    }

    Ok((archive_bytes, included_paths))
}

fn context_too_large_error(item: &str, max_bytes: u64, projected_bytes: u64) -> KeelError {
    let max_mib = max_bytes / (1024 * 1024);
    let limit_label = if max_mib > 0 {
        format!("{max_mib} MiB")
    } else {
        format!("{max_bytes} bytes")
    };
    KeelError::with_detail(
        "BUILD_CONTEXT_TOO_LARGE",
        format!(
            "Build context exceeds maximum allowed size of {limit_label}. Add large directories to .dockerignore."
        ),
        format!("'{item}' reaches {projected_bytes} bytes (limit {max_bytes} bytes)"),
    )
}

#[allow(
    clippy::too_many_arguments,
    reason = "recursive directory walk shares filter, tar builder, path list, and byte budget"
)]
fn append_dir_filtered(
    root: &Path,
    current: &Path,
    rules: &[DockerIgnoreRule],
    dockerfile_rel: &str,
    builder: &mut tar::Builder<&mut Vec<u8>>,
    included_paths: &mut Vec<String>,
    total_bytes: &mut u64,
    max_bytes: u64,
) -> KeelResult<()> {
    let entries = std::fs::read_dir(current).map_err(|err| {
        KeelError::with_detail(
            "BUILD_CONTEXT_READ_FAILED",
            format!("Failed to read directory '{}'", current.display()),
            err.to_string(),
        )
    })?;

    for entry_res in entries {
        let entry = entry_res.map_err(|err| {
            KeelError::with_detail(
                "BUILD_CONTEXT_READ_FAILED",
                "Failed to read build context directory entry",
                err.to_string(),
            )
        })?;
        let path = entry.path();
        let rel_path = path.strip_prefix(root).map_err(|err| {
            KeelError::with_detail(
                "BUILD_CONTEXT_PATH_ERROR",
                "Failed to compute relative path in build context",
                err.to_string(),
            )
        })?;
        let rel_str = rel_path.to_string_lossy().replace('\\', "/");

        let is_target_dockerfile = rel_str == dockerfile_rel;
        if !is_target_dockerfile && is_path_ignored(&rel_str, rules) {
            continue;
        }

        let file_type = entry.file_type().map_err(|err| {
            KeelError::with_detail(
                "BUILD_CONTEXT_READ_FAILED",
                format!("Failed to inspect '{}'", path.display()),
                err.to_string(),
            )
        })?;

        if file_type.is_dir() {
            append_dir_filtered(
                root,
                &path,
                rules,
                dockerfile_rel,
                builder,
                included_paths,
                total_bytes,
                max_bytes,
            )?;
        } else if file_type.is_file() {
            let file_len = entry
                .metadata()
                .map_err(|err| {
                    KeelError::with_detail(
                        "BUILD_CONTEXT_READ_FAILED",
                        format!("Failed to inspect metadata for '{}'", path.display()),
                        err.to_string(),
                    )
                })?
                .len();
            let projected = total_bytes.saturating_add(file_len);
            if projected > max_bytes {
                return Err(context_too_large_error(&rel_str, max_bytes, projected));
            }

            builder
                .append_path_with_name(&path, &rel_str)
                .map_err(|err| {
                    KeelError::with_detail(
                        "BUILD_CONTEXT_TAR_FAILED",
                        format!("Failed to add '{rel_str}' to build context tar"),
                        err.to_string(),
                    )
                })?;
            *total_bytes = projected;
            let archive_len = u64::try_from(builder.get_ref().len()).unwrap_or(u64::MAX);
            if archive_len > max_bytes {
                return Err(context_too_large_error(&rel_str, max_bytes, archive_len));
            }
            included_paths.push(rel_str);
        }
    }

    Ok(())
}

/// Updates a list of [`BuildStep`]s from a raw Docker/BuildKit stream line.
/// Returns `Some(step)` when a step is created or updated.
pub fn apply_build_stream_line(steps: &mut Vec<BuildStep>, raw_line: &str) -> Option<BuildStep> {
    let line = raw_line.trim();
    if line.is_empty() {
        return None;
    }

    // BuildKit format: `#5 [builder 2/4] RUN npm ci` / `#5 CACHED` / `#5 DONE 1.4s` / `#5 ERROR ...`
    if let Some(after_hash) = line.strip_prefix('#') {
        let mut parts = after_hash.splitn(2, char::is_whitespace);
        let idx_str = parts.next()?.trim();
        let rest = parts.next()?.trim();
        if let Ok(index) = idx_str.parse::<u32>() {
            if rest.eq_ignore_ascii_case("CACHED") {
                if let Some(existing) = steps.iter_mut().find(|s| s.index == index) {
                    existing.cached = true;
                    existing.status = BuildStatus::Succeeded;
                    existing.duration_ms = 0;
                    return Some(existing.clone());
                }
                let step = BuildStep {
                    index,
                    command: format!("Step #{index}"),
                    cached: true,
                    duration_ms: 0,
                    status: BuildStatus::Succeeded,
                };
                steps.push(step.clone());
                return Some(step);
            }

            if let Some(done_rest) = rest.strip_prefix("DONE") {
                let duration_ms = parse_duration_ms(done_rest.trim()).unwrap_or(0);
                if let Some(existing) = steps.iter_mut().find(|s| s.index == index) {
                    existing.status = BuildStatus::Succeeded;
                    if !existing.cached {
                        existing.duration_ms = duration_ms;
                    }
                    return Some(existing.clone());
                }
                return None;
            }

            if rest.starts_with("ERROR") {
                if let Some(existing) = steps.iter_mut().find(|s| s.index == index) {
                    existing.status = BuildStatus::Failed;
                    return Some(existing.clone());
                }
                let step = BuildStep {
                    index,
                    command: rest.to_string(),
                    cached: false,
                    duration_ms: 0,
                    status: BuildStatus::Failed,
                };
                steps.push(step.clone());
                return Some(step);
            }

            // Initial step declaration line: `#5 [stage 1/3] FROM node:20`
            if !steps.iter().any(|s| s.index == index) && !rest.starts_with("sha256:") {
                let step = BuildStep {
                    index,
                    command: rest.to_string(),
                    cached: false,
                    duration_ms: 0,
                    status: BuildStatus::Running,
                };
                steps.push(step.clone());
                return Some(step);
            }
        }
    }

    // Classic Docker builder format: `Step 1/5 : FROM node:20-alpine`
    if let Some(after_step) = line.strip_prefix("Step ") {
        if let Some((num_part, cmd_part)) = after_step.split_once(':') {
            let idx_str = num_part.split('/').next().unwrap_or("").trim();
            if let Ok(index) = idx_str.parse::<u32>() {
                // Mark previous running step as succeeded
                if let Some(prev) = steps.last_mut() {
                    if prev.status == BuildStatus::Running {
                        prev.status = BuildStatus::Succeeded;
                    }
                }
                let step = BuildStep {
                    index,
                    command: cmd_part.trim().to_string(),
                    cached: false,
                    duration_ms: 0,
                    status: BuildStatus::Running,
                };
                steps.push(step.clone());
                return Some(step);
            }
        }
    }

    if line.eq_ignore_ascii_case("---> Using cache") {
        if let Some(last) = steps.last_mut() {
            last.cached = true;
            last.status = BuildStatus::Succeeded;
            last.duration_ms = 0;
            return Some(last.clone());
        }
    }

    None
}

fn parse_duration_ms(raw: &str) -> Option<u64> {
    let trimmed = raw.trim();
    if let Some(ms_str) = trimmed.strip_suffix("ms") {
        return ms_str.trim().parse::<f64>().ok().map(|v| v.max(0.0) as u64);
    }
    if let Some(sec_str) = trimmed.strip_suffix('s') {
        return sec_str
            .trim()
            .parse::<f64>()
            .ok()
            .map(|v| (v.max(0.0) * 1000.0).round() as u64);
    }
    None
}

/// Normalizes a Bollard `BuildCache` entry into Keel's [`BuildKitCacheEntry`].
pub fn normalize_buildkit_cache_entry(raw: &BuildCache) -> BuildKitCacheEntry {
    BuildKitCacheEntry {
        id: raw.id.clone().unwrap_or_default(),
        cache_type: raw
            .typ
            .as_ref()
            .map_or_else(|| "regular".to_string(), std::string::ToString::to_string),
        description: raw
            .description
            .clone()
            .filter(|s| !s.trim().is_empty())
            .unwrap_or_else(|| "BuildKit cache layer".to_string()),
        size_bytes: raw.size.and_then(|s| u64::try_from(s).ok()).unwrap_or(0),
        in_use: raw.in_use.unwrap_or(false),
        last_used_at: raw.last_used_at.clone(),
    }
}

pub(crate) fn push_capped_log_line(logs: &mut VecDeque<String>, line: String, cap: usize) {
    let effective_cap = cap.max(1);
    while logs.len() >= effective_cap {
        let _ = logs.pop_front();
    }
    logs.push_back(line);
}

/// Triggers a Docker / `BuildKit` build, streams logs/steps via `on_progress`, and returns the final
/// [`BuildRecord`] along with captured log lines.
pub async fn run_image_build<F>(
    client: &DockerClient,
    registry_manager: RegistryAuthManager,
    spec: &BuildImageSpec,
    on_progress: F,
) -> (BuildRecord, Vec<String>)
where
    F: FnMut(BuildProgressEvent),
{
    run_image_build_with_cancel(
        client,
        registry_manager,
        spec,
        None,
        CancellationToken::new(),
        on_progress,
    )
    .await
}

/// Cancellable variant of [`run_image_build`] supporting pre-assigned IDs and [`CancellationToken`].
pub async fn run_image_build_with_cancel<F>(
    client: &DockerClient,
    registry_manager: RegistryAuthManager,
    spec: &BuildImageSpec,
    build_id_override: Option<String>,
    cancel: CancellationToken,
    mut on_progress: F,
) -> (BuildRecord, Vec<String>)
where
    F: FnMut(BuildProgressEvent),
{
    let build_id = build_id_override.unwrap_or_else(|| Uuid::new_v4().to_string());
    let started_at = now_unix_secs();
    let start_instant = Instant::now();
    let tag = spec.tag.trim().to_string();
    let context_path = spec.context_path.trim().to_string();
    let dockerfile = spec
        .dockerfile
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or("Dockerfile")
        .to_string();

    let mut steps: Vec<BuildStep> = Vec::new();
    let mut logs: VecDeque<String> = VecDeque::new();

    if tag.is_empty() {
        let err_msg = "Image tag cannot be empty (e.g. my-app:latest).".to_string();
        push_capped_log_line(&mut logs, format!("ERROR: {err_msg}"), MAX_BUILD_LOG_LINES);
        on_progress(BuildProgressEvent {
            build_id: build_id.clone(),
            line: format!("ERROR: {err_msg}"),
            step: None,
            status: BuildStatus::Failed,
        });
        return (
            BuildRecord {
                id: build_id,
                tag,
                context_path,
                dockerfile,
                status: BuildStatus::Failed,
                started_at,
                duration_ms: start_instant.elapsed().as_millis() as u64,
                steps,
                error_message: Some(err_msg),
                source: Some("ui".to_string()),
                cached_steps: None,
                total_steps: None,
            },
            Vec::from(logs),
        );
    }

    let context_dir_owned = PathBuf::from(&context_path);
    let dockerfile_owned = dockerfile.clone();
    let tar_result = tokio::task::spawn_blocking(move || {
        build_context_tar(&context_dir_owned, &dockerfile_owned)
    })
    .await
    .map_err(|err| {
        KeelError::with_detail(
            "BUILD_CONTEXT_TASK_FAILED",
            "Build context packaging task failed",
            err.to_string(),
        )
    })
    .and_then(|res| res);

    let tar_bytes = match tar_result {
        Ok((bytes, files)) => {
            let info_line = format!(
                "#0 transferring context: {} file(s) ({} bytes)",
                files.len(),
                bytes.len()
            );
            push_capped_log_line(&mut logs, info_line.clone(), MAX_BUILD_LOG_LINES);
            on_progress(BuildProgressEvent {
                build_id: build_id.clone(),
                line: info_line,
                step: None,
                status: BuildStatus::Running,
            });
            bytes
        }
        Err(err) => {
            let err_msg = err.message.clone();
            push_capped_log_line(&mut logs, format!("ERROR: {err_msg}"), MAX_BUILD_LOG_LINES);
            on_progress(BuildProgressEvent {
                build_id: build_id.clone(),
                line: format!("ERROR: {err_msg}"),
                step: None,
                status: BuildStatus::Failed,
            });
            return (
                BuildRecord {
                    id: build_id,
                    tag,
                    context_path,
                    dockerfile,
                    status: BuildStatus::Failed,
                    started_at,
                    duration_ms: start_instant.elapsed().as_millis() as u64,
                    steps,
                    error_message: Some(err_msg),
                    source: Some("ui".to_string()),
                    cached_steps: None,
                    total_steps: None,
                },
                Vec::from(logs),
            );
        }
    };

    let credentials = tokio::task::spawn_blocking(move || {
        registry_manager
            .resolve_all_credentials()
            .ok()
            .filter(|m| !m.is_empty())
    })
    .await
    .ok()
    .flatten();

    let options = BuildImageOptions {
        dockerfile: dockerfile.clone(),
        t: tag.clone(),
        nocache: spec.no_cache,
        rm: true,
        buildargs: spec.build_args.clone(),
        ..Default::default()
    };

    let mut stream = client
        .docker()
        .build_image(options, credentials, Some(tar_bytes.into()));

    let mut error_message: Option<String> = None;
    let mut cancelled = false;

    loop {
        let next_item = tokio::select! {
            () = cancel.cancelled() => {
                cancelled = true;
                push_capped_log_line(
                    &mut logs,
                    "Build cancelled by user.".to_string(),
                    MAX_BUILD_LOG_LINES,
                );
                None
            }
            item = stream.next() => item,
        };
        let Some(item) = next_item else {
            break;
        };
        match item {
            Ok(info) => {
                if let Some(err_text) = info.error {
                    let mapped = if is_registry_unauthorized_message(&err_text) {
                        map_registry_unauthorized_error(&tag, &err_text).message
                    } else {
                        err_text
                    };
                    push_capped_log_line(
                        &mut logs,
                        format!("ERROR: {mapped}"),
                        MAX_BUILD_LOG_LINES,
                    );
                    error_message = Some(mapped.clone());
                    on_progress(BuildProgressEvent {
                        build_id: build_id.clone(),
                        line: format!("ERROR: {mapped}"),
                        step: None,
                        status: BuildStatus::Failed,
                    });
                    break;
                }
                if let Some(chunk) = info.stream {
                    for line in chunk.lines() {
                        let cleaned = line.trim_end();
                        if cleaned.is_empty() {
                            continue;
                        }
                        push_capped_log_line(&mut logs, cleaned.to_string(), MAX_BUILD_LOG_LINES);
                        let updated_step = apply_build_stream_line(&mut steps, cleaned);
                        on_progress(BuildProgressEvent {
                            build_id: build_id.clone(),
                            line: cleaned.to_string(),
                            step: updated_step,
                            status: BuildStatus::Running,
                        });
                    }
                }
            }
            Err(err) => {
                let raw_err = err.to_string();
                let mapped = if is_registry_unauthorized_message(&raw_err) {
                    map_registry_unauthorized_error(&tag, &raw_err).message
                } else {
                    map_bollard_error("build_image", err).message
                };
                push_capped_log_line(&mut logs, format!("ERROR: {mapped}"), MAX_BUILD_LOG_LINES);
                error_message = Some(mapped.clone());
                on_progress(BuildProgressEvent {
                    build_id: build_id.clone(),
                    line: format!("ERROR: {mapped}"),
                    step: None,
                    status: BuildStatus::Failed,
                });
                break;
            }
        }
    }

    let final_status = if cancelled {
        for step in &mut steps {
            if step.status == BuildStatus::Running {
                step.status = BuildStatus::Cancelled;
            }
        }
        BuildStatus::Cancelled
    } else if error_message.is_some() {
        for step in &mut steps {
            if step.status == BuildStatus::Running {
                step.status = BuildStatus::Failed;
            }
        }
        BuildStatus::Failed
    } else {
        for step in &mut steps {
            if step.status == BuildStatus::Running {
                step.status = BuildStatus::Succeeded;
            }
        }
        BuildStatus::Succeeded
    };

    let duration_ms = start_instant.elapsed().as_millis() as u64;
    let cached_count = u32::try_from(steps.iter().filter(|s| s.cached).count()).unwrap_or(0);
    let total_count = u32::try_from(steps.len()).unwrap_or(0);
    let record = BuildRecord {
        id: build_id.clone(),
        tag,
        context_path,
        dockerfile,
        status: final_status,
        started_at,
        duration_ms,
        steps,
        error_message,
        source: Some("ui".to_string()),
        cached_steps: Some(cached_count),
        total_steps: Some(total_count),
    };

    on_progress(BuildProgressEvent {
        build_id,
        line: match final_status {
            BuildStatus::Succeeded => {
                format!("Build succeeded in {:.2}s", duration_ms as f64 / 1000.0)
            }
            BuildStatus::Failed => "Build failed.".to_string(),
            BuildStatus::Cancelled => "Build cancelled.".to_string(),
            BuildStatus::Running => "Build running.".to_string(),
        },
        step: None,
        status: final_status,
    });

    (record, Vec::from(logs))
}

/// Lists `BuildKit` cache entries from Docker Engine's `/system/df`.
pub async fn list_buildkit_cache_entries(
    client: &DockerClient,
) -> KeelResult<Vec<BuildKitCacheEntry>> {
    let df = client
        .docker()
        .df()
        .await
        .map_err(|err| map_bollard_error("df_build_cache", err))?;

    let mut entries: Vec<BuildKitCacheEntry> = df
        .build_cache
        .unwrap_or_default()
        .iter()
        .map(normalize_buildkit_cache_entry)
        .collect();

    entries.sort_by_key(|entry| std::cmp::Reverse(entry.size_bytes));
    Ok(entries)
}

/// Parses `docker builder prune --force` output for deleted cache count and reclaimed bytes.
pub fn parse_builder_prune_output(stdout: &str) -> (usize, Option<u64>) {
    let mut deleted_count = 0usize;
    let mut in_deleted_section = false;
    let mut reclaimed_bytes: Option<u64> = None;

    for raw_line in stdout.lines() {
        let line = raw_line.trim();
        if line.is_empty() {
            in_deleted_section = false;
            continue;
        }
        if line.starts_with("Deleted build cache objects:") {
            in_deleted_section = true;
            continue;
        }
        if let Some(rest) = line.strip_prefix("Total:") {
            in_deleted_section = false;
            reclaimed_bytes = parse_human_bytes(rest.trim());
            continue;
        }
        if in_deleted_section {
            deleted_count += 1;
        }
    }

    (deleted_count, reclaimed_bytes)
}

fn parse_human_bytes(raw: &str) -> Option<u64> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return None;
    }
    let split_idx = trimmed
        .find(|c: char| !c.is_ascii_digit() && c != '.')
        .unwrap_or(trimmed.len());
    let num_str = trimmed.get(..split_idx)?.trim();
    let unit = trimmed.get(split_idx..)?.trim().to_ascii_uppercase();
    let value: f64 = num_str.parse().ok()?;
    if value < 0.0 {
        return None;
    }
    let multiplier: f64 = match unit.as_str() {
        "" | "B" => 1.0,
        "KB" | "KIB" | "K" => 1024.0,
        "MB" | "MIB" | "M" => 1024.0 * 1024.0,
        "GB" | "GIB" | "G" => 1024.0 * 1024.0 * 1024.0,
        "TB" | "TIB" | "T" => 1024.0 * 1024.0 * 1024.0 * 1024.0,
        _ => return None,
    };
    Some((value * multiplier).round() as u64)
}

const BUILD_PRUNE_TIMEOUT_SECS: u64 = 60;
const MAX_PRUNE_RESPONSE_BYTES: usize = 4 * 1024 * 1024;

/// Decodes a raw HTTP/1.1 response body, handling `Transfer-Encoding: chunked` when present.
pub(crate) fn parse_http_response_json_body(raw: &[u8]) -> KeelResult<(u16, String)> {
    let header_end = raw
        .windows(4)
        .position(|w| w == b"\r\n\r\n")
        .ok_or_else(|| {
            KeelError::new(
                "BUILDKIT_PRUNE_FAILED",
                "Malformed HTTP response from Docker Engine during /build/prune",
            )
        })?;

    let header_text = String::from_utf8_lossy(&raw[..header_end]);
    let status_line = header_text.lines().next().unwrap_or("");
    let status_code = status_line
        .split_whitespace()
        .nth(1)
        .and_then(|code| code.parse::<u16>().ok())
        .ok_or_else(|| {
            KeelError::with_detail(
                "BUILDKIT_PRUNE_FAILED",
                "Could not parse HTTP status from Docker Engine /build/prune response",
                status_line.to_string(),
            )
        })?;

    let is_chunked = header_text.lines().any(|line| {
        let lower = line.to_ascii_lowercase();
        lower.starts_with("transfer-encoding:") && lower.contains("chunked")
    });

    let body_bytes = &raw[header_end + 4..];
    let body = if is_chunked {
        decode_chunked_body(body_bytes)?
    } else {
        String::from_utf8_lossy(body_bytes).trim().to_string()
    };

    Ok((status_code, body))
}

fn decode_chunked_body(mut remaining: &[u8]) -> KeelResult<String> {
    let mut decoded = Vec::new();
    while !remaining.is_empty() {
        let Some(crlf) = remaining.windows(2).position(|w| w == b"\r\n") else {
            break;
        };
        let size_str = String::from_utf8_lossy(&remaining[..crlf]);
        let size_hex = size_str.split(';').next().unwrap_or("").trim();
        let chunk_size = usize::from_str_radix(size_hex, 16).map_err(|err| {
            KeelError::with_detail(
                "BUILDKIT_PRUNE_FAILED",
                "Invalid chunked HTTP encoding in /build/prune response",
                err.to_string(),
            )
        })?;
        remaining = &remaining[crlf + 2..];
        if chunk_size == 0 {
            break;
        }
        if remaining.len() < chunk_size {
            decoded.extend_from_slice(remaining);
            break;
        }
        decoded.extend_from_slice(&remaining[..chunk_size]);
        remaining = &remaining[chunk_size..];
        if remaining.starts_with(b"\r\n") {
            remaining = &remaining[2..];
        }
    }
    Ok(String::from_utf8_lossy(&decoded).trim().to_string())
}

/// Converts a `bollard::models::BuildPruneResponse` into a [`BuildCachePruneResult`].
pub(crate) fn map_build_prune_response(
    response: &BuildPruneResponse,
    fallback_deleted: usize,
    fallback_reclaimed_bytes: u64,
) -> BuildCachePruneResult {
    let api_deleted = response.caches_deleted.as_ref().map_or(0, Vec::len);
    let api_reclaimed = response
        .space_reclaimed
        .and_then(|v| u64::try_from(v).ok())
        .unwrap_or(0);

    BuildCachePruneResult {
        caches_deleted: if api_deleted > 0 {
            api_deleted
        } else {
            fallback_deleted
        },
        space_reclaimed_bytes: if api_reclaimed > 0 {
            api_reclaimed
        } else {
            fallback_reclaimed_bytes
        },
    }
}

async fn post_build_prune_via_http(base_url: &str, all: bool) -> KeelResult<BuildPruneResponse> {
    let trimmed = base_url.trim().trim_end_matches('/');
    let normalized = trimmed
        .strip_prefix("tcp://")
        .map_or_else(|| trimmed.to_string(), |rest| format!("http://{rest}"));
    let url = format!("{normalized}/build/prune?all={all}");

    let http = reqwest::Client::builder()
        .timeout(Duration::from_secs(BUILD_PRUNE_TIMEOUT_SECS))
        .build()
        .map_err(|err| {
            KeelError::with_detail(
                "BUILDKIT_PRUNE_FAILED",
                "Failed to build HTTP client for /build/prune",
                err.to_string(),
            )
        })?;

    let resp = http.post(&url).send().await.map_err(|err| {
        KeelError::with_detail(
            "BUILDKIT_PRUNE_FAILED",
            "Failed to call Docker Engine POST /build/prune",
            err.to_string(),
        )
    })?;

    let status = resp.status();
    let body = resp.text().await.map_err(|err| {
        KeelError::with_detail(
            "BUILDKIT_PRUNE_FAILED",
            "Failed reading Docker Engine /build/prune response",
            err.to_string(),
        )
    })?;

    if !status.is_success() {
        return Err(KeelError::with_detail(
            "BUILDKIT_PRUNE_FAILED",
            format!("Docker Engine /build/prune returned HTTP {status}"),
            body,
        ));
    }

    if body.trim().is_empty() {
        return Ok(BuildPruneResponse::default());
    }

    serde_json::from_str::<BuildPruneResponse>(&body).map_err(|err| {
        KeelError::with_detail(
            "BUILDKIT_PRUNE_FAILED",
            "Failed to decode Docker Engine /build/prune JSON response",
            err.to_string(),
        )
    })
}

#[cfg(windows)]
async fn post_build_prune_via_named_pipe(
    pipe_endpoint: &str,
    all: bool,
) -> KeelResult<BuildPruneResponse> {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::net::windows::named_pipe::ClientOptions;

    let win_pipe = pipe_endpoint
        .trim()
        .strip_prefix("npipe://")
        .unwrap_or(pipe_endpoint.trim())
        .replace('/', r"\");

    let work = async move {
        let mut pipe = ClientOptions::new().open(&win_pipe).map_err(|err| {
            KeelError::with_detail(
                "ENGINE_OFFLINE",
                format!("Failed to open Docker Named Pipe '{win_pipe}' for /build/prune"),
                err.to_string(),
            )
        })?;

        let request = format!(
            "POST /build/prune?all={all} HTTP/1.1\r\nHost: localhost\r\nConnection: close\r\nContent-Length: 0\r\n\r\n"
        );
        pipe.write_all(request.as_bytes()).await.map_err(|err| {
            KeelError::with_detail(
                "BUILDKIT_PRUNE_FAILED",
                "Failed writing /build/prune request to Named Pipe",
                err.to_string(),
            )
        })?;
        let _ = pipe.flush().await;

        let mut buf = Vec::with_capacity(4096);
        let mut chunk = [0u8; 4096];
        loop {
            let n = pipe.read(&mut chunk).await.map_err(|err| {
                KeelError::with_detail(
                    "BUILDKIT_PRUNE_FAILED",
                    "Failed reading /build/prune response from Named Pipe",
                    err.to_string(),
                )
            })?;
            if n == 0 {
                break;
            }
            if buf.len().saturating_add(n) > MAX_PRUNE_RESPONSE_BYTES {
                return Err(KeelError::new(
                    "BUILDKIT_PRUNE_FAILED",
                    "Docker /build/prune response exceeded maximum size limit",
                ));
            }
            buf.extend_from_slice(&chunk[..n]);
        }

        let (status, body) = parse_http_response_json_body(&buf)?;
        if !(200..300).contains(&status) {
            return Err(KeelError::with_detail(
                "BUILDKIT_PRUNE_FAILED",
                format!("Docker Engine /build/prune returned HTTP {status}"),
                body,
            ));
        }

        if body.is_empty() {
            return Ok(BuildPruneResponse::default());
        }

        serde_json::from_str::<BuildPruneResponse>(&body).map_err(|err| {
            KeelError::with_detail(
                "BUILDKIT_PRUNE_FAILED",
                "Failed to decode Docker Engine /build/prune JSON response",
                err.to_string(),
            )
        })
    };

    tokio::time::timeout(Duration::from_secs(BUILD_PRUNE_TIMEOUT_SECS), work)
        .await
        .map_err(|_| {
            KeelError::new(
                "BUILDKIT_PRUNE_TIMEOUT",
                "Docker Engine /build/prune timed out",
            )
        })?
}

/// Prunes `BuildKit` cache entries natively via Docker Engine `POST /build/prune`
/// (zero dependency on external `docker.exe` CLI in `PATH`).
pub async fn prune_buildkit_cache_entries(
    client: &DockerClient,
    all: bool,
) -> KeelResult<BuildCachePruneResult> {
    let before_entries = list_buildkit_cache_entries(client)
        .await
        .unwrap_or_default();
    let before_total: u64 = before_entries.iter().map(|e| e.size_bytes).sum();

    let endpoint = client.active_endpoint();
    let lower = endpoint.trim().to_ascii_lowercase();
    let response = if lower.starts_with("http://") || lower.starts_with("tcp://") {
        post_build_prune_via_http(&endpoint, all).await?
    } else {
        #[cfg(windows)]
        {
            post_build_prune_via_named_pipe(&endpoint, all).await?
        }
        #[cfg(not(windows))]
        {
            return Err(KeelError::new(
                "BUILDKIT_PRUNE_UNSUPPORTED",
                "Named pipe /build/prune is only supported on Windows",
            ));
        }
    };

    let after_entries = list_buildkit_cache_entries(client)
        .await
        .unwrap_or_default();
    let after_total: u64 = after_entries.iter().map(|e| e.size_bytes).sum();

    let result = map_build_prune_response(
        &response,
        before_entries.len().saturating_sub(after_entries.len()),
        before_total.saturating_sub(after_total),
    );

    info!(
        caches_deleted = result.caches_deleted,
        space_reclaimed_bytes = result.space_reclaimed_bytes,
        all,
        "Pruned BuildKit cache via native Docker Engine API"
    );

    Ok(result)
}

fn now_unix_secs() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_secs() as i64)
}

#[cfg(test)]
mod prune_api_tests {
    use super::*;

    #[test]
    fn parses_plain_and_chunked_http_build_prune_responses() {
        let plain = b"HTTP/1.1 200 OK\r\nContent-Type: application/json\r\n\r\n{\"CachesDeleted\":[\"id1\",\"id2\"],\"SpaceReclaimed\":4096}";
        let (status, body) = parse_http_response_json_body(plain).expect("parse plain");
        assert_eq!(status, 200);
        let parsed: BuildPruneResponse = serde_json::from_str(&body).expect("json");
        let mapped = map_build_prune_response(&parsed, 0, 0);
        assert_eq!(mapped.caches_deleted, 2);
        assert_eq!(mapped.space_reclaimed_bytes, 4096);

        let chunked_json = "{\"CachesDeleted\":[\"c1\"],\"SpaceReclaimed\":1024}";
        let chunked = format!(
            "HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\n{:x}\r\n{}\r\n0\r\n\r\n",
            chunked_json.len(),
            chunked_json
        );
        let (status2, body2) =
            parse_http_response_json_body(chunked.as_bytes()).expect("parse chunked");
        assert_eq!(status2, 200);
        let parsed2: BuildPruneResponse = serde_json::from_str(&body2).expect("chunked json");
        let mapped2 = map_build_prune_response(&parsed2, 0, 0);
        assert_eq!(mapped2.caches_deleted, 1);
        assert_eq!(mapped2.space_reclaimed_bytes, 1024);
    }

    #[test]
    fn map_build_prune_response_uses_fallback_when_api_omits_counts() {
        let empty = BuildPruneResponse::default();
        let mapped = map_build_prune_response(&empty, 3, 2048);
        assert_eq!(mapped.caches_deleted, 3);
        assert_eq!(mapped.space_reclaimed_bytes, 2048);
    }

    #[test]
    fn build_context_tar_enforces_size_limit_and_respects_dockerignore() {
        let dir = std::env::temp_dir().join(format!("keel-context-cap-{}", Uuid::new_v4()));
        std::fs::create_dir_all(&dir).expect("create temp context dir");
        std::fs::write(dir.join("Dockerfile"), "FROM scratch\nCOPY small.txt /\n")
            .expect("write Dockerfile");
        std::fs::write(dir.join("small.txt"), "hello").expect("write small file");
        std::fs::write(dir.join("huge.bin"), vec![b'x'; 8192]).expect("write large file");

        let err = build_context_tar_with_limit(&dir, "Dockerfile", 4096)
            .expect_err("oversized file should fail before exceeding cap");
        assert_eq!(err.code, "BUILD_CONTEXT_TOO_LARGE");

        // Ignored oversized file must NOT trigger the cap.
        std::fs::write(dir.join(".dockerignore"), "huge.bin\n").expect("write .dockerignore");
        let (_bytes, included) = build_context_tar_with_limit(&dir, "Dockerfile", 4096)
            .expect("ignored large file should allow context build");
        assert!(included.contains(&"small.txt".to_string()));
        assert!(!included.contains(&"huge.bin".to_string()));

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn push_capped_log_line_retains_most_recent_lines_up_to_cap() {
        let mut logs = VecDeque::new();
        for i in 0..10 {
            push_capped_log_line(&mut logs, format!("line-{i}"), 3);
        }
        let collected: Vec<String> = logs.into_iter().collect();
        assert_eq!(collected, vec!["line-7", "line-8", "line-9"]);
    }
}

/// Classifies whether a Docker/BuildKit build failure message indicates an OOM or heap crash
/// (`exit code: 137` SIGKILL, `exit code: 134` Node/V8 abort, or explicit memory exhaustion).
pub fn is_oom_build_error(message: &str) -> bool {
    let lower = message.to_ascii_lowercase();
    lower.contains("exit code: 137")
        || lower.contains("exit code: 134")
        || lower.contains("out of memory")
        || lower.contains("javascript heap")
        || lower.contains("oomkilled")
        || lower.contains("killed\n")
        || lower.ends_with("killed")
}

#[cfg(test)]
mod path_guard_tests {
    use super::*;

    #[test]
    fn oom_build_error_classifier_detects_137_134_and_heap_oom() {
        assert!(is_oom_build_error(
            r#"process "/bin/sh -c npm run build" did not complete successfully: exit code: 134"#
        ));
        assert!(is_oom_build_error("exit code: 137"));
        assert!(is_oom_build_error(
            "FATAL ERROR: JavaScript heap out of memory"
        ));
        assert!(!is_oom_build_error("Dockerfile not found"));
    }

    #[test]
    fn build_context_tar_rejects_unc_and_dockerfile_escapes() {
        let unc_err = build_context_tar(Path::new(r"\\attacker.example\share\ctx"), "Dockerfile")
            .expect_err("UNC context_dir must fail");
        assert_eq!(unc_err.code, "BUILD_CONTEXT_INVALID_PATH");

        let dir = std::env::temp_dir().join(format!("keel_build_guard_{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir).expect("create temp ctx");
        std::fs::write(dir.join("Dockerfile"), "FROM scratch\n").expect("write Dockerfile");

        for bad_df in [
            "../outside/Dockerfile",
            "sub/../../outside/Dockerfile",
            "/etc/passwd",
            r"C:\Windows\System32\cmd.exe",
            r"\\attacker.example\share\Dockerfile",
            r"\\?\C:\Dockerfile",
        ] {
            let err = build_context_tar(&dir, bad_df)
                .expect_err("escaping or absolute/UNC dockerfile_rel must fail");
            assert_eq!(err.code, "DOCKERFILE_OUTSIDE_CONTEXT");
        }

        let _ = std::fs::remove_dir_all(&dir);
    }
}
