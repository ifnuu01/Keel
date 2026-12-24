use super::container_stats::ContainerStatsSampler;
use crate::contracts::{ContainerState, ContainerUsage, DockerDeltaEvent, TelemetrySnapshot};
use crate::docker::{self, DockerClient};
use crate::state::{AppState, KEEL_WSL_DISTRO};
use crate::wsl::decode_windows_output;
#[cfg(windows)]
use crate::wsl::CREATE_NO_WINDOW;
use bollard::models::SystemDataUsageResponse;
use std::future::Future;
use std::process::Stdio;
use std::sync::atomic::{AtomicBool, Ordering};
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

/// Decoupled `Docker` `/system/df` probe cadence in seconds (avoids heavy VHDX disk scans every 3s).
pub const DISK_USAGE_PROBE_INTERVAL_SECS: u64 = 60;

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

    /// Clears cached WSL memory metrics and probe timestamp (used on engine offline/sleep).
    pub fn reset(&mut self) {
        self.last_probed_at = None;
        self.cached = None;
    }
}

/// Pure cadence guard ensuring `Docker` `GET /system/df` runs at most once per
/// [`DISK_USAGE_PROBE_INTERVAL_SECS`] unless invalidated by a disk-mutating `DockerDeltaEvent`.
#[derive(Debug, Default)]
pub struct DiskUsageProbeCache {
    last_probed_at: Option<Instant>,
    cached: Option<(f64, f64)>,
}

impl DiskUsageProbeCache {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn should_probe(&self, now: Instant, dirty: bool) -> bool {
        dirty
            || self.last_probed_at.is_none_or(|last| {
                now.saturating_duration_since(last)
                    >= Duration::from_secs(DISK_USAGE_PROBE_INTERVAL_SECS)
            })
    }

    pub fn record_success(&mut self, now: Instant, disk_used_gb: f64, reclaimable_mb: f64) {
        self.last_probed_at = Some(now);
        self.cached = Some((disk_used_gb, reclaimable_mb));
    }

    /// Records a failed or timed-out `/system/df` probe without clobbering the last valid
    /// cached metrics and advances the probe timestamp to prevent 3-second retry storms.
    pub fn record_failure(&mut self, now: Instant) {
        self.last_probed_at = Some(now);
    }

    pub fn cached(&self) -> Option<(f64, f64)> {
        self.cached
    }

    pub fn cached_or_zero(&self) -> (f64, f64) {
        self.cached.unwrap_or((0.0, 0.0))
    }

    /// Clears cached disk usage metrics and probe timestamp (used on engine offline/sleep).
    pub fn reset(&mut self) {
        self.last_probed_at = None;
        self.cached = None;
    }
}

/// Returns `true` when a `DockerDeltaEvent` can change image, volume, `BuildKit` cache, or
/// container writable-layer disk usage and should invalidate [`DiskUsageProbeCache`].
pub fn is_disk_mutating_docker_event(event: &DockerDeltaEvent) -> bool {
    if event.entity_type.eq_ignore_ascii_case("image")
        || event.entity_type.eq_ignore_ascii_case("volume")
        || event.entity_type.eq_ignore_ascii_case("builder")
    {
        return true;
    }

    event.entity_type.eq_ignore_ascii_case("container")
        && (event.action.eq_ignore_ascii_case("create")
            || event.action.eq_ignore_ascii_case("destroy"))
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

fn is_engine_sleeping_or_waking() -> bool {
    docker::is_named_pipe_sleeping() || docker::is_named_pipe_waking()
}

fn build_hidden_async_command(program: &str) -> tokio::process::Command {
    let mut cmd = tokio::process::Command::new(program);
    cmd.kill_on_drop(true)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null());
    #[cfg(windows)]
    cmd.creation_flags(CREATE_NO_WINDOW);
    cmd
}

async fn find_running_wsl_distro() -> Option<String> {
    let mut list_cmd = build_hidden_async_command("wsl.exe");
    list_cmd.args(["-l", "-v"]);
    let output = list_cmd.output().await.ok()?;
    if !output.status.success() {
        return None;
    }
    parse_running_wsl_distro_bytes(&output.stdout)
}

/// Resolves the active running WSL2 distro and reads `/proc/meminfo` from it
/// using `tokio::process::Command` with `CREATE_NO_WINDOW` (`0x08000000`) and `kill_on_drop(true)`.
/// Never spawns `wsl.exe` while sleeping or waking and never blocks longer than `WSL_PROBE_TIMEOUT_MS`.
async fn probe_wsl_meminfo() -> Option<(String, f64, f64)> {
    if is_engine_sleeping_or_waking() {
        return None;
    }

    let fut = async {
        // Listing distros costs another `wsl.exe`; skip it when Keel already runs the engine.
        let distro = match docker::active_wsl_bridge_distro() {
            Some(distro) => distro,
            None => find_running_wsl_distro().await?,
        };

        if is_engine_sleeping_or_waking() {
            return None;
        }

        let mut mem_cmd = build_hidden_async_command("wsl.exe");
        mem_cmd.args(["-d", &distro, "--", "cat", "/proc/meminfo"]);
        let mem_output = mem_cmd.output().await.ok()?;
        if !mem_output.status.success() {
            return None;
        }
        let text = decode_windows_output(&mem_output.stdout);
        let (used_mb, limit_mb) = parse_proc_meminfo(&text)?;
        Some((distro, used_mb, limit_mb))
    };

    tokio::time::timeout(Duration::from_millis(WSL_PROBE_TIMEOUT_MS), fut)
        .await
        .ok()
        .flatten()
}

#[derive(Debug, Default)]
struct DockerTelemetryProbe {
    engine_online: bool,
    disk_used_gb: f64,
    reclaimable_mb: f64,
    running_containers: u32,
    total_containers: u32,
    container_usage: Vec<ContainerUsage>,
    active_endpoint: Option<String>,
}

/// Probes `Docker` Engine liveness, cached `/system/df` disk usage, and container counts with strict timeouts.
/// Never falls back to `DockerClient::connect_default()` and never probes while sleeping or waking.
async fn probe_docker_telemetry(
    client: Option<&DockerClient>,
    disk_cache: &mut DiskUsageProbeCache,
    disk_dirty: Option<&AtomicBool>,
) -> DockerTelemetryProbe {
    if is_engine_sleeping_or_waking() {
        disk_cache.reset();
        return DockerTelemetryProbe::default();
    }

    let Some(active_client) = client else {
        disk_cache.reset();
        return DockerTelemetryProbe::default();
    };

    // An answered container list already proves the engine is up, so `_ping` is only needed when
    // the list fails. Each call opens its own pipe connection and TLS session.
    let containers = match tokio::time::timeout(
        Duration::from_millis(DOCKER_PROBE_TIMEOUT_MS),
        docker::list_containers(active_client, true),
    )
    .await
    {
        Ok(Ok(list)) => list,
        failed => {
            let ping = tokio::time::timeout(
                Duration::from_millis(DOCKER_PROBE_TIMEOUT_MS),
                active_client.ping_once(),
            )
            .await;
            if !matches!(ping, Ok(Ok(_))) {
                disk_cache.reset();
                return DockerTelemetryProbe::default();
            }
            debug!(
                timed_out = failed.is_err(),
                "Docker list_containers failed while engine is online"
            );
            Vec::new()
        }
    };

    let now = Instant::now();
    let dirty = disk_dirty.is_some_and(|flag| flag.swap(false, Ordering::AcqRel));
    let should_probe_df = disk_cache.should_probe(now, dirty);
    let active_endpoint = Some(active_client.active_endpoint());

    let df_res = if should_probe_df {
        Some(
            tokio::time::timeout(
                Duration::from_millis(DOCKER_PROBE_TIMEOUT_MS),
                active_client.docker().df(),
            )
            .await,
        )
    } else {
        None
    };

    match df_res {
        Some(Ok(Ok(df))) => {
            let (disk_used_gb, reclaimable_mb) = compute_docker_disk_usage(&df);
            disk_cache.record_success(now, disk_used_gb, reclaimable_mb);
        }
        Some(Ok(Err(err))) => {
            debug!(
                error = %err,
                "Docker /system/df failed while engine is online; preserving cached disk metrics"
            );
            disk_cache.record_failure(now);
        }
        Some(Err(_)) => {
            debug!("Docker /system/df timed out; preserving cached disk metrics");
            disk_cache.record_failure(now);
        }
        None => {}
    }

    let (disk_used_gb, reclaimable_mb) = disk_cache.cached_or_zero();

    let total_containers = u32::try_from(containers.len()).unwrap_or(u32::MAX);
    let container_usage: Vec<ContainerUsage> = containers
        .into_iter()
        .filter(|c| c.state == ContainerState::Running)
        .map(|c| ContainerUsage {
            id: c.id,
            ..ContainerUsage::default()
        })
        .collect();

    DockerTelemetryProbe {
        engine_online: true,
        disk_used_gb,
        reclaimable_mb,
        running_containers: u32::try_from(container_usage.len()).unwrap_or(u32::MAX),
        total_containers,
        container_usage,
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

#[derive(Debug, Clone, Copy)]
struct SampleParams {
    configured_wsl_memory_gb: u32,
    active_alerts: u32,
    skip_engine_probes: bool,
}

fn build_host_only_snapshot(
    keel_ram_mb: f64,
    cpu_pct: f64,
    configured_wsl_memory_gb: u32,
    active_alerts: u32,
) -> TelemetrySnapshot {
    TelemetrySnapshot {
        engine_online: false,
        keel_ram_mb,
        wsl_used_mb: 0.0,
        wsl_limit_mb: f64::from(configured_wsl_memory_gb.max(1)) * 1024.0,
        cpu_pct,
        disk_used_gb: 0.0,
        reclaimable_mb: 0.0,
        active_alerts,
        sampled_at: unix_epoch_secs(),
        running_containers: 0,
        total_containers: 0,
        active_endpoint: None,
        wsl_distro: None,
        containers_ram_mb: 0.0,
        container_usage: Vec::new(),
    }
}

/// Collects a host-only `TelemetrySnapshot` (`keel_ram_mb`, `cpu_pct`, `wsl_limit_mb`) with
/// `engine_online: false` and `wsl_used_mb: 0.0`, executing zero `Docker` calls and zero `wsl.exe` spawns.
pub async fn sample_host_only(
    configured_wsl_memory_gb: u32,
    active_alerts: u32,
) -> TelemetrySnapshot {
    let mut host = HostMetricsSampler::new();
    let cpu_warmup = host.remaining_cpu_warmup();
    if !cpu_warmup.is_zero() {
        tokio::time::sleep(cpu_warmup).await;
    }
    let (keel_ram_mb, cpu_pct) = host.sample_keel_ram_and_cpu();
    build_host_only_snapshot(
        keel_ram_mb,
        cpu_pct,
        configured_wsl_memory_gb,
        active_alerts,
    )
}

/// Collects a single `TelemetrySnapshot` cleanly, even when `Docker` Engine or WSL2 is offline/sleeping.
pub async fn sample_once(
    docker_client: Option<&DockerClient>,
    configured_wsl_memory_gb: u32,
    active_alerts: u32,
) -> TelemetrySnapshot {
    if is_engine_sleeping_or_waking() || docker_client.is_none() {
        return sample_host_only(configured_wsl_memory_gb, active_alerts).await;
    }
    let mut host = HostMetricsSampler::new();
    let mut wsl_cache = WslProbeCache::new();
    let mut disk_cache = DiskUsageProbeCache::new();
    sample_with_host(
        &mut host,
        &mut wsl_cache,
        &mut disk_cache,
        docker_client,
        None,
        configured_wsl_memory_gb,
        active_alerts,
    )
    .await
}

trait TelemetryProbes {
    fn probe_docker(
        &self,
        disk_cache: &mut DiskUsageProbeCache,
    ) -> impl Future<Output = DockerTelemetryProbe>;

    fn probe_wsl(&self) -> impl Future<Output = Option<(String, f64, f64)>>;
}

struct LiveTelemetryProbes<'a> {
    docker_client: Option<&'a DockerClient>,
    disk_dirty: Option<&'a AtomicBool>,
}

impl TelemetryProbes for LiveTelemetryProbes<'_> {
    fn probe_docker(
        &self,
        disk_cache: &mut DiskUsageProbeCache,
    ) -> impl Future<Output = DockerTelemetryProbe> {
        probe_docker_telemetry(self.docker_client, disk_cache, self.disk_dirty)
    }

    fn probe_wsl(&self) -> impl Future<Output = Option<(String, f64, f64)>> {
        probe_wsl_meminfo()
    }
}

async fn sample_with_host(
    host: &mut HostMetricsSampler,
    wsl_cache: &mut WslProbeCache,
    disk_cache: &mut DiskUsageProbeCache,
    docker_client: Option<&DockerClient>,
    disk_dirty: Option<&AtomicBool>,
    configured_wsl_memory_gb: u32,
    active_alerts: u32,
) -> TelemetrySnapshot {
    let params = SampleParams {
        configured_wsl_memory_gb,
        active_alerts,
        skip_engine_probes: is_engine_sleeping_or_waking() || docker_client.is_none(),
    };
    let probes = LiveTelemetryProbes {
        docker_client,
        disk_dirty,
    };
    let snapshot = sample_with_probes(host, wsl_cache, disk_cache, params, &probes).await;

    if is_engine_sleeping_or_waking() {
        wsl_cache.reset();
        disk_cache.reset();
        return build_host_only_snapshot(
            snapshot.keel_ram_mb,
            snapshot.cpu_pct,
            configured_wsl_memory_gb,
            active_alerts,
        );
    }

    snapshot
}

async fn sample_with_probes<P: TelemetryProbes>(
    host: &mut HostMetricsSampler,
    wsl_cache: &mut WslProbeCache,
    disk_cache: &mut DiskUsageProbeCache,
    params: SampleParams,
    probes: &P,
) -> TelemetrySnapshot {
    if params.skip_engine_probes {
        wsl_cache.reset();
        disk_cache.reset();
        let cpu_warmup = host.remaining_cpu_warmup();
        if !cpu_warmup.is_zero() {
            tokio::time::sleep(cpu_warmup).await;
        }
        let (keel_ram_mb, cpu_pct) = host.sample_keel_ram_and_cpu();
        return build_host_only_snapshot(
            keel_ram_mb,
            cpu_pct,
            params.configured_wsl_memory_gb,
            params.active_alerts,
        );
    }

    let cpu_warmup = host.remaining_cpu_warmup();
    let (docker_probe, ()) = tokio::join!(probes.probe_docker(disk_cache), async move {
        if !cpu_warmup.is_zero() {
            tokio::time::sleep(cpu_warmup).await;
        }
    });

    if !docker_probe.engine_online {
        wsl_cache.reset();
        disk_cache.reset();
        let (keel_ram_mb, cpu_pct) = host.sample_keel_ram_and_cpu();
        return build_host_only_snapshot(
            keel_ram_mb,
            cpu_pct,
            params.configured_wsl_memory_gb,
            params.active_alerts,
        );
    }

    // Only after the engine answered: running a command in a stopped distro starts it, which would
    // undo the user's `wsl --shutdown` every few seconds.
    if wsl_cache.should_probe(Instant::now()) {
        let fresh = probes.probe_wsl().await;
        wsl_cache.record(Instant::now(), fresh);
    }
    let wsl_mem = wsl_cache.cached();
    let (keel_ram_mb, cpu_pct) = host.sample_keel_ram_and_cpu();

    let configured_limit_mb = f64::from(params.configured_wsl_memory_gb.max(1)) * 1024.0;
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
        active_alerts: params.active_alerts,
        sampled_at: unix_epoch_secs(),
        running_containers: docker_probe.running_containers,
        total_containers: docker_probe.total_containers,
        active_endpoint: docker_probe.active_endpoint,
        wsl_distro,
        containers_ram_mb: 0.0,
        container_usage: docker_probe.container_usage,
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
            let mut disk_cache = DiskUsageProbeCache::new();
            let mut container_stats = ContainerStatsSampler::default();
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
                        if !window.is_visible().unwrap_or(false)
                            || window.is_minimized().unwrap_or(false)
                        {
                            debug!("Main window hidden or minimized; pausing telemetry sample");
                            continue;
                        }

                        let state = app.state::<AppState>();
                        let configured_gb = state.config.read().await.wsl_memory_gb;
                        let active_alerts = state.telemetry.read().await.active_alerts;
                        let client = state.docker_client.read().await.clone();

                        let mut snapshot = sample_with_host(
                            &mut host,
                            &mut wsl_cache,
                            &mut disk_cache,
                            client.as_ref(),
                            Some(state.disk_usage_dirty_flag()),
                            configured_gb,
                            active_alerts,
                        )
                        .await;
                        snapshot.containers_ram_mb = round_one_decimal(
                            container_stats
                                .fill(client.as_ref(), &mut snapshot.container_usage)
                                .await,
                        );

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

        cache.reset();
        assert!(cache.should_probe(t0 + Duration::from_secs(3)));
        assert_eq!(cache.cached(), None);
    }

    #[test]
    fn disk_usage_probe_cache_enforces_sixty_second_cadence_and_dirty_invalidation() {
        let mut cache = DiskUsageProbeCache::new();
        let t0 = Instant::now();
        assert!(cache.should_probe(t0, false));

        cache.record_success(t0, 4.2, 512.0);
        assert_eq!(cache.cached(), Some((4.2, 512.0)));
        assert_eq!(cache.cached_or_zero(), (4.2, 512.0));
        assert!(!cache.should_probe(t0 + Duration::from_secs(3), false));
        assert!(!cache.should_probe(t0 + Duration::from_secs(59), false));
        assert!(cache.should_probe(t0 + Duration::from_secs(3), true));
        assert!(cache.should_probe(
            t0 + Duration::from_secs(DISK_USAGE_PROBE_INTERVAL_SECS),
            false
        ));

        cache.reset();
        assert_eq!(cache.cached(), None);
        assert_eq!(cache.cached_or_zero(), (0.0, 0.0));
        assert!(cache.should_probe(t0 + Duration::from_secs(3), false));
    }

    #[test]
    fn disk_usage_probe_cache_preserves_last_valid_values_on_timeout_or_error() {
        let mut cache = DiskUsageProbeCache::new();
        let t0 = Instant::now();
        cache.record_success(t0, 4.2, 512.0);

        let t_fail = t0 + Duration::from_secs(DISK_USAGE_PROBE_INTERVAL_SECS);
        assert!(cache.should_probe(t_fail, false));
        cache.record_failure(t_fail);

        assert_eq!(cache.cached(), Some((4.2, 512.0)));
        assert_eq!(cache.cached_or_zero(), (4.2, 512.0));
        assert!(!cache.should_probe(t_fail + Duration::from_secs(3), false));
        assert!(cache.should_probe(t_fail + Duration::from_secs(3), true));
    }

    #[test]
    fn disk_mutating_docker_event_classifier_filters_disk_events_accurately() {
        let mk = |entity_type: &str, action: &str| DockerDeltaEvent {
            entity_type: entity_type.to_string(),
            action: action.to_string(),
            entity_id: "id-1".to_string(),
            timestamp: 1_800_000_000,
        };

        assert!(is_disk_mutating_docker_event(&mk("image", "pull")));
        assert!(is_disk_mutating_docker_event(&mk("image", "delete")));
        assert!(is_disk_mutating_docker_event(&mk("volume", "create")));
        assert!(is_disk_mutating_docker_event(&mk("volume", "destroy")));
        assert!(is_disk_mutating_docker_event(&mk("builder", "prune")));
        assert!(is_disk_mutating_docker_event(&mk("container", "create")));
        assert!(is_disk_mutating_docker_event(&mk("container", "destroy")));

        assert!(!is_disk_mutating_docker_event(&mk("container", "start")));
        assert!(!is_disk_mutating_docker_event(&mk("container", "stop")));
        assert!(!is_disk_mutating_docker_event(&mk("container", "die")));
        assert!(!is_disk_mutating_docker_event(&mk(
            "container",
            "exec_start"
        )));
        assert!(!is_disk_mutating_docker_event(&mk("network", "connect")));
        assert!(!is_disk_mutating_docker_event(&mk("daemon", "reload")));
    }

    #[tokio::test]
    async fn probe_docker_telemetry_none_never_wakes_and_resets_disk_cache() {
        let mut disk_cache = DiskUsageProbeCache::new();
        disk_cache.record_success(Instant::now(), 3.5, 256.0);
        let dirty = AtomicBool::new(true);

        let probe = probe_docker_telemetry(None, &mut disk_cache, Some(&dirty)).await;

        assert!(!probe.engine_online);
        assert_eq!(probe.disk_used_gb, 0.0);
        assert_eq!(probe.reclaimable_mb, 0.0);
        assert_eq!(probe.running_containers, 0);
        assert_eq!(probe.total_containers, 0);
        assert_eq!(probe.active_endpoint, None);
        assert_eq!(disk_cache.cached(), None);
    }

    struct MockProbes {
        docker_calls: AtomicUsize,
        wsl_calls: AtomicUsize,
        online: bool,
    }

    impl TelemetryProbes for MockProbes {
        fn probe_docker(
            &self,
            disk_cache: &mut DiskUsageProbeCache,
        ) -> impl Future<Output = DockerTelemetryProbe> {
            self.docker_calls.fetch_add(1, Ordering::SeqCst);
            std::future::ready(if self.online {
                disk_cache.record_success(Instant::now(), 2.5, 64.0);
                DockerTelemetryProbe {
                    engine_online: true,
                    disk_used_gb: 2.5,
                    reclaimable_mb: 64.0,
                    running_containers: 1,
                    total_containers: 2,
                    container_usage: Vec::new(),
                    active_endpoint: Some("//./pipe/keel_docker_engine".to_string()),
                }
            } else {
                DockerTelemetryProbe::default()
            })
        }

        fn probe_wsl(&self) -> impl Future<Output = Option<(String, f64, f64)>> {
            self.wsl_calls.fetch_add(1, Ordering::SeqCst);
            std::future::ready(if self.online {
                Some(("keel-wsl".to_string(), 512.0, 4096.0))
            } else {
                None
            })
        }
    }

    #[tokio::test]
    async fn sleep_and_waking_guard_executes_zero_docker_or_wsl_probes_and_resets_caches() {
        let mut host = HostMetricsSampler::new();
        let mut wsl_cache = WslProbeCache::new();
        wsl_cache.record(
            Instant::now(),
            Some(("keel-wsl".to_string(), 768.0, 4096.0)),
        );
        let mut disk_cache = DiskUsageProbeCache::new();
        disk_cache.record_success(Instant::now(), 6.4, 512.0);

        let probes = MockProbes {
            docker_calls: AtomicUsize::new(0),
            wsl_calls: AtomicUsize::new(0),
            online: true,
        };

        let snap = sample_with_probes(
            &mut host,
            &mut wsl_cache,
            &mut disk_cache,
            SampleParams {
                configured_wsl_memory_gb: 4,
                active_alerts: 3,
                skip_engine_probes: true,
            },
            &probes,
        )
        .await;

        assert_eq!(probes.docker_calls.load(Ordering::SeqCst), 0);
        assert_eq!(probes.wsl_calls.load(Ordering::SeqCst), 0);
        assert!(!snap.engine_online);
        assert_eq!(snap.wsl_used_mb, 0.0);
        assert_eq!(snap.wsl_limit_mb, 4096.0);
        assert_eq!(snap.wsl_distro, None);
        assert_eq!(snap.disk_used_gb, 0.0);
        assert_eq!(snap.reclaimable_mb, 0.0);
        assert_eq!(snap.active_alerts, 3);
        assert!(snap.keel_ram_mb >= 0.0);
        assert!(snap.cpu_pct >= 0.0);
        assert_eq!(wsl_cache.cached(), None);
        assert_eq!(disk_cache.cached(), None);
    }

    #[tokio::test]
    async fn offline_docker_probe_resets_wsl_and_disk_caches() {
        let mut host = HostMetricsSampler::new();
        let mut wsl_cache = WslProbeCache::new();
        wsl_cache.record(
            Instant::now(),
            Some(("keel-wsl".to_string(), 600.0, 4096.0)),
        );
        let mut disk_cache = DiskUsageProbeCache::new();
        disk_cache.record_success(Instant::now(), 5.0, 128.0);

        let probes = MockProbes {
            docker_calls: AtomicUsize::new(0),
            wsl_calls: AtomicUsize::new(0),
            online: false,
        };

        let snap = sample_with_probes(
            &mut host,
            &mut wsl_cache,
            &mut disk_cache,
            SampleParams {
                configured_wsl_memory_gb: 6,
                active_alerts: 1,
                skip_engine_probes: false,
            },
            &probes,
        )
        .await;

        assert!(!snap.engine_online);
        assert_eq!(snap.wsl_used_mb, 0.0);
        assert_eq!(snap.wsl_limit_mb, 6144.0);
        assert_eq!(snap.disk_used_gb, 0.0);
        assert_eq!(snap.running_containers, 0);
        assert_eq!(wsl_cache.cached(), None);
        assert_eq!(disk_cache.cached(), None);

        // With the caches now empty a WSL reading is due, but it would start a stopped distro.
        let params = SampleParams {
            configured_wsl_memory_gb: 6,
            active_alerts: 1,
            skip_engine_probes: false,
        };
        sample_with_probes(&mut host, &mut wsl_cache, &mut disk_cache, params, &probes).await;
        assert_eq!(probes.docker_calls.load(Ordering::SeqCst), 2);
        assert_eq!(probes.wsl_calls.load(Ordering::SeqCst), 0);
    }

    #[tokio::test]
    async fn wake_transition_resumes_sampling_and_refreshes_disk_and_wsl_caches() {
        let mut host = HostMetricsSampler::new();
        let mut wsl_cache = WslProbeCache::new();
        let mut disk_cache = DiskUsageProbeCache::new();
        let probes = MockProbes {
            docker_calls: AtomicUsize::new(0),
            wsl_calls: AtomicUsize::new(0),
            online: true,
        };

        // 1. Sleeping / waking ticks execute 0 probes and keep caches cleared.
        for _ in 0..2 {
            let sleep_snap = sample_with_probes(
                &mut host,
                &mut wsl_cache,
                &mut disk_cache,
                SampleParams {
                    configured_wsl_memory_gb: 4,
                    active_alerts: 0,
                    skip_engine_probes: true,
                },
                &probes,
            )
            .await;
            assert!(!sleep_snap.engine_online);
        }
        assert_eq!(probes.docker_calls.load(Ordering::SeqCst), 0);
        assert_eq!(probes.wsl_calls.load(Ordering::SeqCst), 0);

        // 2. Engine wakes up -> immediate probe refreshes both caches on the first awake tick.
        let awake_snap = sample_with_probes(
            &mut host,
            &mut wsl_cache,
            &mut disk_cache,
            SampleParams {
                configured_wsl_memory_gb: 4,
                active_alerts: 0,
                skip_engine_probes: false,
            },
            &probes,
        )
        .await;

        assert_eq!(probes.docker_calls.load(Ordering::SeqCst), 1);
        assert_eq!(probes.wsl_calls.load(Ordering::SeqCst), 1);
        assert!(awake_snap.engine_online);
        assert_eq!(awake_snap.disk_used_gb, 2.5);
        assert_eq!(awake_snap.reclaimable_mb, 64.0);
        assert_eq!(awake_snap.wsl_used_mb, 512.0);
        assert_eq!(awake_snap.wsl_distro.as_deref(), Some("keel-wsl"));
        assert_eq!(disk_cache.cached(), Some((2.5, 64.0)));
    }
}
