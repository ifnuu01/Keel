use crate::contracts::{ContainerState, TelemetrySnapshot};
use crate::docker::{self, DockerClient};
use crate::state::{AppState, KEEL_WSL_DISTRO};
use crate::wsl::{build_hidden_command, decode_windows_output};
use bollard::models::SystemDataUsageResponse;
use std::sync::Mutex;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};
use sysinfo::{CpuRefreshKind, Pid, ProcessRefreshKind, ProcessesToUpdate, RefreshKind, System};
use tauri::{AppHandle, Emitter, Manager};
use tokio_util::sync::CancellationToken;
use tracing::{debug, warn};

/// Tauri event emitted to the `"main"` window every 3 seconds while visible.
pub const TELEMETRY_EVENT_NAME: &str = "telemetry:snapshot";

/// Sampling cadence in seconds while the main window is open.
pub const TELEMETRY_INTERVAL_SECS: u64 = 3;

/// Decoupled WSL2 `/proc/meminfo` probe cadence in seconds (avoids spawning `wsl.exe` every 3s).
pub const WSL_PROBE_INTERVAL_SECS: u64 = 12;

/// Pure cadence guard ensuring `wsl.exe` `/proc/meminfo` probes run at most once per [`WSL_PROBE_INTERVAL_SECS`].
#[derive(Debug, Default)]
pub struct WslProbeCache {
    last_probed_at: Option<Instant>,
    cached: Option<(String, f64, f64)>,
}

impl WslProbeCache {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn should_probe(&self, now: Instant) -> bool {
        self.last_probed_at.is_none_or(|last| {
            now.saturating_duration_since(last) >= Duration::from_secs(WSL_PROBE_INTERVAL_SECS)
        })
    }

    pub fn record(&mut self, now: Instant, value: Option<(String, f64, f64)>) {
        self.last_probed_at = Some(now);
        self.cached = value;
    }

    pub fn cached(&self) -> Option<(String, f64, f64)> {
        self.cached.clone()
    }
}

const WSL_PROBE_TIMEOUT_MS: u64 = 1_500;
const DOCKER_PROBE_TIMEOUT_MS: u64 = 2_000;
const BYTES_PER_MB: f64 = 1024.0 * 1024.0;
const BYTES_PER_GB: f64 = 1024.0 * 1024.0 * 1024.0;

fn round_one_decimal(value: f64) -> f64 {
    if !value.is_finite() || value < 0.0 {
        return 0.0;
    }
    (value * 10.0).round() / 10.0
}

fn unix_epoch_secs() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_secs() as i64)
}

/// Parses Linux `/proc/meminfo` text into `(used_mb, limit_mb)`.
///
/// Prefers `MemAvailable` when present; falls back to `MemFree + Buffers + Cached`.
pub fn parse_proc_meminfo(content: &str) -> Option<(f64, f64)> {
    let mut mem_total_kb: Option<u64> = None;
    let mut mem_available_kb: Option<u64> = None;
    let mut mem_free_kb: Option<u64> = None;
    let mut buffers_kb: u64 = 0;
    let mut cached_kb: u64 = 0;

    for line in content.lines() {
        let Some((key, rest)) = line.split_once(':') else {
            continue;
        };
        let value = rest
            .split_whitespace()
            .next()
            .and_then(|token| token.parse::<u64>().ok());

        let Some(kb) = value else {
            continue;
        };

        match key.trim() {
            "MemTotal" => mem_total_kb = Some(kb),
            "MemAvailable" => mem_available_kb = Some(kb),
            "MemFree" => mem_free_kb = Some(kb),
            "Buffers" => buffers_kb = kb,
            "Cached" => cached_kb = kb,
            _ => {}
        }
    }

    let total_kb = mem_total_kb?;
    if total_kb == 0 {
        return None;
    }

    let available_kb = mem_available_kb
        .or_else(|| {
            mem_free_kb.map(|free| free.saturating_add(buffers_kb).saturating_add(cached_kb))
        })
        .unwrap_or(0)
        .min(total_kb);

    let used_kb = total_kb.saturating_sub(available_kb);
    let used_mb = round_one_decimal(used_kb as f64 / 1024.0);
    let limit_mb = round_one_decimal(total_kb as f64 / 1024.0);
    Some((used_mb, limit_mb))
}

/// Computes `(disk_used_gb, reclaimable_mb)` from Docker Engine's `/system/df` response.
///
/// - `disk_used_gb` = Images + Volumes + `BuildKit` Cache
/// - `reclaimable_mb` = Dangling images + Unused volumes + Reclaimable `BuildKit` cache
pub fn compute_docker_disk_usage(df: &SystemDataUsageResponse) -> (f64, f64) {
    let mut total_bytes: u64 = 0;
    let mut reclaimable_bytes: u64 = 0;

    if let Some(images) = &df.images {
        for img in images {
            let size = u64::try_from(img.size).unwrap_or(0);
            total_bytes = total_bytes.saturating_add(size);

            let is_dangling = img.repo_tags.is_empty()
                || img
                    .repo_tags
                    .iter()
                    .all(|tag| tag.trim().is_empty() || tag == "<none>:<none>");
            if is_dangling && img.containers <= 0 {
                reclaimable_bytes = reclaimable_bytes.saturating_add(size);
            }
        }
    }

    if let Some(volumes) = &df.volumes {
        for vol in volumes {
            if let Some(usage) = &vol.usage_data {
                let size = u64::try_from(usage.size).unwrap_or(0);
                total_bytes = total_bytes.saturating_add(size);
                if usage.ref_count <= 0 {
                    reclaimable_bytes = reclaimable_bytes.saturating_add(size);
                }
            }
        }
    }

    if let Some(build_cache) = &df.build_cache {
        for entry in build_cache {
            let size = entry.size.and_then(|s| u64::try_from(s).ok()).unwrap_or(0);
            total_bytes = total_bytes.saturating_add(size);
            if !entry.in_use.unwrap_or(false) {
                reclaimable_bytes = reclaimable_bytes.saturating_add(size);
            }
        }
    }

    let disk_used_gb = round_one_decimal(total_bytes as f64 / BYTES_PER_GB);
    let reclaimable_mb = round_one_decimal(reclaimable_bytes as f64 / BYTES_PER_MB);
    (disk_used_gb, reclaimable_mb)
}

/// Decodes raw `wsl.exe -l -v` output (UTF-16LE with/without BOM or UTF-8) and selects
/// the preferred running WSL2 distro:
/// 1. `keel-wsl` if Running (WSL2)
/// 2. `Ubuntu` if Running (WSL2)
/// 3. First Running WSL2 distro that is not `docker-desktop-data`
pub fn parse_running_wsl_distro_bytes(bytes: &[u8]) -> Option<String> {
    let decoded = decode_windows_output(bytes);
    parse_running_wsl_distro(&decoded)
}

/// Parses decoded `wsl.exe -l -v` text to select the active running WSL2 distro.
pub fn parse_running_wsl_distro(raw_output: &str) -> Option<String> {
    let cleaned_all = raw_output.replace(['\u{feff}', '\0'], "");
    let mut running_distros: Vec<String> = Vec::new();

    for line in cleaned_all.lines() {
        let trimmed = line.trim().trim_start_matches('*').trim();
        if trimmed.is_empty() {
            continue;
        }
        let tokens: Vec<&str> = trimmed.split_whitespace().collect();
        if tokens.len() < 3 {
            continue;
        }
        if tokens[0].eq_ignore_ascii_case("NAME") {
            continue;
        }

        let version = tokens[tokens.len() - 1];
        let state = tokens[tokens.len() - 2];
        let name = tokens[..tokens.len() - 2].join(" ");

        if !state.eq_ignore_ascii_case("Running") || version != "2" {
            continue;
        }
        if name.eq_ignore_ascii_case("docker-desktop-data") {
            continue;
        }

        running_distros.push(name);
    }

    if let Some(keel) = running_distros
        .iter()
        .find(|name| name.eq_ignore_ascii_case(KEEL_WSL_DISTRO))
    {
        return Some(keel.clone());
    }

    if let Some(ubuntu) = running_distros
        .iter()
        .find(|name| name.eq_ignore_ascii_case("Ubuntu"))
    {
        return Some(ubuntu.clone());
    }

    running_distros.into_iter().next()
}

/// Resolves the active running WSL2 distro via `wsl.exe -l -v` and reads `/proc/meminfo` from it
/// using `wsl.exe` with `CREATE_NO_WINDOW` (`0x08000000`).
/// Never flashes a console window and never blocks longer than `WSL_PROBE_TIMEOUT_MS`.
async fn probe_wsl_meminfo() -> Option<(String, f64, f64)> {
    let task = tokio::task::spawn_blocking(|| {
        let mut list_cmd = build_hidden_command("wsl.exe");
        list_cmd.args(["-l", "-v"]);
        let list_output = list_cmd.output().ok()?;
        if !list_output.status.success() {
            return None;
        }
        let distro = parse_running_wsl_distro_bytes(&list_output.stdout)?;

        let mut mem_cmd = build_hidden_command("wsl.exe");
        mem_cmd.args(["-d", &distro, "--", "cat", "/proc/meminfo"]);
        let mem_output = mem_cmd.output().ok()?;
        if !mem_output.status.success() {
            return None;
        }
        let text = decode_windows_output(&mem_output.stdout);
        let (used_mb, limit_mb) = parse_proc_meminfo(&text)?;
        Some((distro, used_mb, limit_mb))
    });

    match tokio::time::timeout(Duration::from_millis(WSL_PROBE_TIMEOUT_MS), task).await {
        Ok(Ok(result)) => result,
        Ok(Err(_)) | Err(_) => None,
    }
}

#[derive(Debug, Default)]
struct DockerTelemetryProbe {
    engine_online: bool,
    disk_used_gb: f64,
    reclaimable_mb: f64,
    running_containers: u32,
    total_containers: u32,
    containers_ram_mb: f64,
    active_endpoint: Option<String>,
}

/// Probes Docker Engine liveness, disk usage (`/system/df`), and container counts with strict timeouts.
async fn probe_docker_telemetry(client: Option<&DockerClient>) -> DockerTelemetryProbe {
    let owned_fallback;
    let active_client = match client {
        Some(c) => c,
        None => match DockerClient::connect_default() {
            Ok(c) => {
                owned_fallback = c;
                &owned_fallback
            }
            Err(_) => return DockerTelemetryProbe::default(),
        },
    };

    let ping_res = tokio::time::timeout(
        Duration::from_millis(DOCKER_PROBE_TIMEOUT_MS),
        active_client.ping_once(),
    )
    .await;

    let engine_online = matches!(ping_res, Ok(Ok(_)));
    if !engine_online {
        return DockerTelemetryProbe::default();
    }

    let active_endpoint = Some(active_client.active_endpoint());
    let (df_res, containers_res) = tokio::join!(
        tokio::time::timeout(
            Duration::from_millis(DOCKER_PROBE_TIMEOUT_MS),
            active_client.docker().df(),
        ),
        tokio::time::timeout(
            Duration::from_millis(DOCKER_PROBE_TIMEOUT_MS),
            docker::list_containers(active_client, true),
        )
    );

    let (disk_used_gb, reclaimable_mb) = match df_res {
        Ok(Ok(df)) => compute_docker_disk_usage(&df),
        Ok(Err(err)) => {
            debug!(error = %err, "Docker /system/df failed while engine is online");
            (0.0, 0.0)
        }
        Err(_) => {
            debug!("Docker /system/df timed out");
            (0.0, 0.0)
        }
    };

    let (running_containers, total_containers, containers_ram_mb) = match containers_res {
        Ok(Ok(list)) => {
            let total = u32::try_from(list.len()).unwrap_or(u32::MAX);
            let running = u32::try_from(
                list.iter()
                    .filter(|c| c.state == ContainerState::Running)
                    .count(),
            )
            .unwrap_or(u32::MAX);
            let ram_mb = round_one_decimal(
                list.iter()
                    .filter(|c| c.state == ContainerState::Running)
                    .filter_map(|c| c.memory_mb)
                    .sum::<f64>(),
            );
            (running, total, ram_mb)
        }
        Ok(Err(err)) => {
            debug!(error = %err, "Docker list_containers failed while engine is online");
            (0, 0, 0.0)
        }
        Err(_) => {
            debug!("Docker list_containers timed out");
            (0, 0, 0.0)
        }
    };

    DockerTelemetryProbe {
        engine_online: true,
        disk_used_gb,
        reclaimable_mb,
        running_containers,
        total_containers,
        containers_ram_mb,
        active_endpoint,
    }
}

/// Stateful lightweight host sampler backed by `sysinfo`.
/// Refreshes ONLY the current Keel PID and CPU usage (never scans all OS processes).
struct HostMetricsSampler {
    system: System,
    self_pid: Pid,
    last_cpu_refresh: Instant,
}

impl HostMetricsSampler {
    fn new() -> Self {
        let mut system = System::new_with_specifics(
            RefreshKind::nothing()
                .with_cpu(CpuRefreshKind::everything())
                .with_processes(ProcessRefreshKind::nothing().with_memory()),
        );
        let self_pid = Pid::from_u32(std::process::id());
        system.refresh_processes_specifics(
            ProcessesToUpdate::Some(&[self_pid]),
            false,
            ProcessRefreshKind::nothing().with_memory(),
        );
        system.refresh_cpu_usage();
        Self {
            system,
            self_pid,
            last_cpu_refresh: Instant::now(),
        }
    }

    fn remaining_cpu_warmup(&self) -> Duration {
        sysinfo::MINIMUM_CPU_UPDATE_INTERVAL.saturating_sub(self.last_cpu_refresh.elapsed())
    }

    fn sample_keel_ram_and_cpu(&mut self) -> (f64, f64) {
        self.system.refresh_processes_specifics(
            ProcessesToUpdate::Some(&[self.self_pid]),
            false,
            ProcessRefreshKind::nothing().with_memory(),
        );
        self.system.refresh_cpu_usage();
        self.last_cpu_refresh = Instant::now();

        let keel_ram_bytes = self
            .system
            .process(self.self_pid)
            .map_or(0, sysinfo::Process::memory);
        let keel_ram_mb = round_one_decimal(keel_ram_bytes as f64 / BYTES_PER_MB);
        let cpu_pct =
            round_one_decimal(f64::from(self.system.global_cpu_usage()).clamp(0.0, 100.0));
        (keel_ram_mb, cpu_pct)
    }
}

/// Collects a single `TelemetrySnapshot` cleanly, even when Docker Engine or WSL2 is offline.
pub async fn sample_once(
    docker_client: Option<&DockerClient>,
    configured_wsl_memory_gb: u32,
    active_alerts: u32,
) -> TelemetrySnapshot {
    let mut host = HostMetricsSampler::new();
    let mut wsl_cache = WslProbeCache::new();
    sample_with_host(
        &mut host,
        &mut wsl_cache,
        docker_client,
        configured_wsl_memory_gb,
        active_alerts,
    )
    .await
}

async fn sample_with_host(
    host: &mut HostMetricsSampler,
    wsl_cache: &mut WslProbeCache,
    docker_client: Option<&DockerClient>,
    configured_wsl_memory_gb: u32,
    active_alerts: u32,
) -> TelemetrySnapshot {
    let now = Instant::now();
    let should_probe_wsl = wsl_cache.should_probe(now);
    let cpu_warmup = host.remaining_cpu_warmup();
    let (docker_probe, wsl_mem_fresh, ()) = tokio::join!(
        probe_docker_telemetry(docker_client),
        async {
            if should_probe_wsl {
                Some(probe_wsl_meminfo().await)
            } else {
                None
            }
        },
        async move {
            if !cpu_warmup.is_zero() {
                tokio::time::sleep(cpu_warmup).await;
            }
        }
    );
    if let Some(fresh) = wsl_mem_fresh {
        wsl_cache.record(Instant::now(), fresh);
    }
    let wsl_mem = wsl_cache.cached();
    let (keel_ram_mb, cpu_pct) = host.sample_keel_ram_and_cpu();

    let configured_limit_mb = f64::from(configured_wsl_memory_gb.max(1)) * 1024.0;
    let (wsl_used_mb, wsl_limit_mb, wsl_distro) = match wsl_mem {
        Some((distro, used, limit)) => (used, limit, Some(distro)),
        None => (0.0, configured_limit_mb, None),
    };

    TelemetrySnapshot {
        engine_online: docker_probe.engine_online,
        keel_ram_mb,
        wsl_used_mb,
        wsl_limit_mb,
        cpu_pct,
        disk_used_gb: docker_probe.disk_used_gb,
        reclaimable_mb: docker_probe.reclaimable_mb,
        active_alerts,
        sampled_at: unix_epoch_secs(),
        running_containers: docker_probe.running_containers,
        total_containers: docker_probe.total_containers,
        active_endpoint: docker_probe.active_endpoint,
        wsl_distro,
        containers_ram_mb: docker_probe.containers_ram_mb,
    }
}

/// Guards the window-visible-only telemetry loop with a `CancellationToken`.
///
/// Rapid window Close & Reopen races are serialized through an internal `Mutex`,
/// cancelling any prior token before spawning a new loop so duplicate Tokio tasks can never exist.
pub struct TelemetryController {
    active_token: Mutex<Option<CancellationToken>>,
}

impl Default for TelemetryController {
    fn default() -> Self {
        Self::new()
    }
}

impl TelemetryController {
    pub fn new() -> Self {
        Self {
            active_token: Mutex::new(None),
        }
    }

    /// Returns `true` if a telemetry loop is currently active and uncancelled.
    pub fn is_running(&self) -> bool {
        match self.active_token.lock() {
            Ok(guard) => guard.as_ref().is_some_and(|token| !token.is_cancelled()),
            Err(_) => false,
        }
    }

    /// Cancels any active telemetry loop immediately (used when destroying the main window to tray).
    pub fn stop(&self) {
        if let Ok(mut guard) = self.active_token.lock() {
            if let Some(prev) = guard.take() {
                prev.cancel();
            }
        }
    }

    /// Starts (or cleanly restarts) the 3-second telemetry loop while the `"main"` window is open.
    pub fn start(&self, app: AppHandle) {
        let token = CancellationToken::new();
        let child_token = token.clone();

        if let Ok(mut guard) = self.active_token.lock() {
            if let Some(prev) = guard.replace(token) {
                prev.cancel();
            }
        }

        let _handle = tauri::async_runtime::spawn(async move {
            let mut host = HostMetricsSampler::new();
            let mut wsl_cache = WslProbeCache::new();
            let mut interval = tokio::time::interval(Duration::from_secs(TELEMETRY_INTERVAL_SECS));
            interval.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);

            loop {
                tokio::select! {
                    () = child_token.cancelled() => {
                        debug!("Telemetry sampler loop stopped via CancellationToken");
                        break;
                    }
                    _ = interval.tick() => {
                        // Self-terminate if main window was destroyed or hidden to tray.
                        let Some(window) = app.get_webview_window("main") else {
                            debug!("Main window closed; suspending telemetry loop");
                            break;
                        };
                        if !window.is_visible().unwrap_or(false) {
                            debug!("Main window hidden; pausing telemetry sample");
                            continue;
                        }

                        let state = app.state::<AppState>();
                        let configured_gb = state.config.read().await.wsl_memory_gb;
                        let active_alerts = state.telemetry.read().await.active_alerts;
                        let client = state.docker_client.read().await.clone();

                        let snapshot = sample_with_host(
                            &mut host,
                            &mut wsl_cache,
                            client.as_ref(),
                            configured_gb,
                            active_alerts,
                        )
                        .await;

                        {
                            let mut guard = state.telemetry.write().await;
                            *guard = snapshot.clone();
                        }

                        if let Some(window) = app.get_webview_window("main") {
                            if let Err(err) = window.emit(TELEMETRY_EVENT_NAME, &snapshot) {
                                warn!(error = %err, "Failed to emit telemetry snapshot to main window");
                            }
                        } else {
                            break;
                        }
                    }
                }
            }
        });
    }

    /// Spawns a custom cancellable background loop (used by unit tests to verify rapid start/stop races).
    #[cfg(test)]
    fn start_custom_loop<F>(&self, runner: F) -> CancellationToken
    where
        F: FnOnce(CancellationToken) -> tokio::task::JoinHandle<()>,
    {
        let token = CancellationToken::new();
        if let Ok(mut guard) = self.active_token.lock() {
            if let Some(prev) = guard.replace(token.clone()) {
                prev.cancel();
            }
        }
        let _handle = runner(token.clone());
        token
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use bollard::models::{BuildCache, ImageSummary, Volume, VolumeUsageData};
    use std::collections::HashMap;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::Arc;

    #[test]
    fn parses_proc_meminfo_with_mem_available() {
        let raw = "\
MemTotal:        4194304 kB
MemFree:         2097152 kB
MemAvailable:    3145728 kB
Buffers:          131072 kB
Cached:           917504 kB
";
        let parsed = parse_proc_meminfo(raw);
        assert_eq!(parsed, Some((1024.0, 4096.0)));
    }

    #[test]
    fn parses_proc_meminfo_fallback_without_mem_available() {
        let raw = "\
MemTotal:        2097152 kB
MemFree:          524288 kB
Buffers:          262144 kB
Cached:           262144 kB
";
        let parsed = parse_proc_meminfo(raw);
        assert_eq!(parsed, Some((1024.0, 2048.0)));
    }

    #[test]
    fn parses_invalid_proc_meminfo_as_none() {
        assert_eq!(parse_proc_meminfo(""), None);
        assert_eq!(parse_proc_meminfo("MemTotal: 0 kB\n"), None);
    }

    #[test]
    fn computes_disk_used_and_reclaimable_from_docker_df() {
        let gib = 1024 * 1024 * 1024_i64;
        let mib = 1024 * 1024_i64;

        let df = SystemDataUsageResponse {
            layers_size: None,
            images: Some(vec![
                // Tagged active image: 1 GiB (not reclaimable)
                ImageSummary {
                    id: "sha256:active".to_string(),
                    parent_id: String::new(),
                    repo_tags: vec!["postgres:16".to_string()],
                    repo_digests: Vec::new(),
                    created: 0,
                    size: gib,
                    shared_size: 0,
                    virtual_size: None,
                    labels: HashMap::new(),
                    containers: 1,
                    manifests: None,
                },
                // Dangling unused image: 256 MiB (reclaimable)
                ImageSummary {
                    id: "sha256:dangling".to_string(),
                    parent_id: String::new(),
                    repo_tags: vec!["<none>:<none>".to_string()],
                    repo_digests: Vec::new(),
                    created: 0,
                    size: 256 * mib,
                    shared_size: 0,
                    virtual_size: None,
                    labels: HashMap::new(),
                    containers: 0,
                    manifests: None,
                },
            ]),
            containers: None,
            volumes: Some(vec![
                // In-use volume: 512 MiB
                Volume {
                    name: "pg_data".to_string(),
                    driver: "local".to_string(),
                    mountpoint: "/var/lib/docker/volumes/pg_data".to_string(),
                    created_at: None,
                    status: None,
                    labels: HashMap::new(),
                    scope: None,
                    cluster_volume: None,
                    options: HashMap::new(),
                    usage_data: Some(VolumeUsageData {
                        size: 512 * mib,
                        ref_count: 1,
                    }),
                },
                // Unused volume: 128 MiB (reclaimable)
                Volume {
                    name: "orphan_vol".to_string(),
                    driver: "local".to_string(),
                    mountpoint: "/var/lib/docker/volumes/orphan_vol".to_string(),
                    created_at: None,
                    status: None,
                    labels: HashMap::new(),
                    scope: None,
                    cluster_volume: None,
                    options: HashMap::new(),
                    usage_data: Some(VolumeUsageData {
                        size: 128 * mib,
                        ref_count: 0,
                    }),
                },
            ]),
            build_cache: Some(vec![
                // Unused build cache: 128 MiB (reclaimable)
                BuildCache {
                    id: Some("bc-1".to_string()),
                    size: Some(128 * mib),
                    in_use: Some(false),
                    ..Default::default()
                },
            ]),
        };

        let (disk_used_gb, reclaimable_mb) = compute_docker_disk_usage(&df);
        // Total = 1 GiB + 256 MiB + 512 MiB + 128 MiB + 128 MiB = 2.0 GiB
        assert_eq!(disk_used_gb, 2.0);
        // Reclaimable = 256 MiB + 128 MiB + 128 MiB = 512.0 MiB
        assert_eq!(reclaimable_mb, 512.0);
    }

    #[tokio::test]
    async fn rapid_close_and_reopen_never_duplicates_telemetry_loops() {
        let controller = TelemetryController::new();
        let active_workers = Arc::new(AtomicUsize::new(0));

        let mut tokens = Vec::new();
        for _ in 0..5 {
            let counter = Arc::clone(&active_workers);
            let token = controller.start_custom_loop(move |tok| {
                tokio::spawn(async move {
                    counter.fetch_add(1, Ordering::SeqCst);
                    tok.cancelled().await;
                    counter.fetch_sub(1, Ordering::SeqCst);
                })
            });
            tokens.push(token);
        }

        // First 4 tokens must be cancelled immediately; only the 5th remains active.
        for tok in &tokens[..4] {
            assert!(tok.is_cancelled());
        }
        assert!(!tokens[4].is_cancelled());

        tokio::time::sleep(Duration::from_millis(30)).await;
        assert_eq!(active_workers.load(Ordering::SeqCst), 1);
        assert!(controller.is_running());

        // Closing to tray stops the remaining loop cleanly.
        controller.stop();
        assert!(tokens[4].is_cancelled());

        tokio::time::sleep(Duration::from_millis(30)).await;
        assert_eq!(active_workers.load(Ordering::SeqCst), 0);
        assert!(!controller.is_running());
    }

    fn encode_utf16le(text: &str, with_bom: bool) -> Vec<u8> {
        let mut bytes = if with_bom {
            vec![0xFF, 0xFE]
        } else {
            Vec::new()
        };
        for unit in text.encode_utf16() {
            bytes.extend_from_slice(&unit.to_le_bytes());
        }
        bytes
    }

    #[test]
    fn parses_utf16le_wsl_list_with_bom_and_prefers_ubuntu_when_keel_stopped() {
        let output = "\
  NAME                   STATE           VERSION\r\n\
* Ubuntu                 Running         2\r\n\
  docker-desktop-data    Running         2\r\n\
  keel-wsl               Stopped         2\r\n";
        let raw_bytes = encode_utf16le(output, true);
        assert_eq!(
            parse_running_wsl_distro_bytes(&raw_bytes).as_deref(),
            Some("Ubuntu")
        );
    }

    #[test]
    fn parses_wsl_list_prefers_keel_wsl_over_ubuntu_and_ignores_wsl1() {
        let output = "\
  NAME                   STATE           VERSION\r\n\
  LegacyWSL1             Running         1\r\n\
* Ubuntu                 Running         2\r\n\
  keel-wsl               Running         2\r\n";
        let raw_bytes = encode_utf16le(output, false);
        assert_eq!(
            parse_running_wsl_distro_bytes(&raw_bytes).as_deref(),
            Some("keel-wsl")
        );
    }

    #[test]
    fn parses_wsl_list_falls_back_to_first_running_non_data_distro_or_none() {
        let with_other = "\
  NAME                   STATE           VERSION\r\n\
  docker-desktop-data    Running         2\r\n\
  Ubuntu-24.04           Running         2\r\n\
  keel-wsl               Stopped         2\r\n";
        assert_eq!(
            parse_running_wsl_distro_bytes(&encode_utf16le(with_other, true)).as_deref(),
            Some("Ubuntu-24.04")
        );

        let all_stopped_or_data = "\
  NAME                   STATE           VERSION\r\n\
  docker-desktop-data    Running         2\r\n\
  Ubuntu                 Stopped         2\r\n\
  keel-wsl               Stopped         2\r\n";
        assert_eq!(
            parse_running_wsl_distro_bytes(&encode_utf16le(all_stopped_or_data, true)),
            None
        );

        // Also strips stray embedded nulls in UTF-8 payloads
        assert_eq!(
            parse_running_wsl_distro("\u{feff}  NAME STATE VERSION\n* Ubuntu\0 Running 2\n")
                .as_deref(),
            Some("Ubuntu")
        );
    }

    #[tokio::test]
    async fn offline_engine_still_reports_keel_ram_mb_cleanly() {
        let cfg = crate::docker::DockerClientConfig::with_pipe(
            "//./pipe/keel_nonexistent_telemetry_pipe_99999",
        );
        let offline_client = DockerClient::connect(cfg).ok();
        let snap = sample_once(offline_client.as_ref(), 4, 2).await;

        assert!(!snap.engine_online);
        assert!(snap.keel_ram_mb >= 0.0);
        assert_eq!(snap.disk_used_gb, 0.0);
        assert_eq!(snap.reclaimable_mb, 0.0);
        assert_eq!(snap.running_containers, 0);
        assert_eq!(snap.total_containers, 0);
        assert_eq!(snap.active_endpoint, None);
        assert_eq!(snap.active_alerts, 2);
        assert!(snap.sampled_at > 0);
    }

    #[test]
    fn wsl_probe_cache_enforces_twelve_second_minimum_cadence() {
        let mut cache = WslProbeCache::new();
        let t0 = Instant::now();
        assert!(cache.should_probe(t0));

        cache.record(t0, Some(("keel-wsl".to_string(), 512.0, 4096.0)));
        assert!(!cache.should_probe(t0 + Duration::from_secs(3)));
        assert!(!cache.should_probe(t0 + Duration::from_secs(11)));
        assert!(cache.should_probe(t0 + Duration::from_secs(WSL_PROBE_INTERVAL_SECS)));
        assert_eq!(
            cache.cached(),
            Some(("keel-wsl".to_string(), 512.0, 4096.0))
        );
    }
}
