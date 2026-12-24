//! Per-container CPU and memory usage for the visible window.

use crate::contracts::ContainerUsage;
use crate::docker::DockerClient;
use bollard::container::{MemoryStats, MemoryStatsStats, StatsOptions};
use futures_util::StreamExt as _;
use std::collections::HashMap;
use std::time::{Duration, Instant};

/// Every reading opens its own Named Pipe connection, so it runs less often than the 3s snapshot.
pub const CONTAINER_STATS_INTERVAL: Duration = Duration::from_secs(6);
const CONTAINER_STATS_TIMEOUT: Duration = Duration::from_secs(2);
const MAX_PARALLEL_READS: usize = 4;
const BYTES_PER_MB: f64 = 1024.0 * 1024.0;

#[derive(Debug, Clone, Copy)]
struct CpuReading {
    at: Instant,
    total_ns: u64,
}

struct UsageReading {
    cpu: CpuReading,
    memory_mb: Option<f64>,
    memory_limit_mb: Option<f64>,
}

/// Turns Docker's running CPU totals into percentages by remembering the previous reading.
#[derive(Default)]
pub struct ContainerStatsSampler {
    last_run: Option<Instant>,
    previous: HashMap<String, CpuReading>,
    latest: HashMap<String, ContainerUsage>,
}

impl ContainerStatsSampler {
    /// Fills `usage` (one entry per running container) in place and returns the total memory in MB.
    pub async fn fill(
        &mut self,
        client: Option<&DockerClient>,
        usage: &mut [ContainerUsage],
    ) -> f64 {
        let Some(client) = client.filter(|_| !usage.is_empty()) else {
            *self = Self::default();
            return 0.0;
        };

        let has_new = usage.iter().any(|u| !self.latest.contains_key(&u.id));
        let due = self
            .last_run
            .is_none_or(|last| last.elapsed() >= CONTAINER_STATS_INTERVAL);
        if due || has_new {
            self.last_run = Some(Instant::now());
            let ids: Vec<String> = usage.iter().map(|u| u.id.clone()).collect();
            let readings: Vec<(String, Option<UsageReading>)> = futures_util::stream::iter(ids)
                .map(|id| async move {
                    let reading = read_usage(client, &id).await;
                    (id, reading)
                })
                .buffer_unordered(MAX_PARALLEL_READS)
                .collect()
                .await;
            self.record(readings);
        }

        for entry in usage.iter_mut() {
            if let Some(known) = self.latest.get(&entry.id) {
                entry.clone_from(known);
            }
        }
        usage.iter().filter_map(|u| u.memory_mb).sum()
    }

    fn record(&mut self, readings: Vec<(String, Option<UsageReading>)>) {
        let mut previous = HashMap::with_capacity(readings.len());
        let mut latest = HashMap::with_capacity(readings.len());
        for (id, reading) in readings {
            let Some(reading) = reading else {
                continue;
            };
            let cpu_pct = self
                .previous
                .get(&id)
                .and_then(|before| cpu_percent(*before, reading.cpu));
            previous.insert(id.clone(), reading.cpu);
            latest.insert(
                id.clone(),
                ContainerUsage {
                    id,
                    cpu_pct,
                    memory_mb: reading.memory_mb,
                    memory_limit_mb: reading.memory_limit_mb,
                },
            );
        }
        self.previous = previous;
        self.latest = latest;
    }
}

/// CPU use between two readings, where 100% is one full core (the same scale as `docker stats`).
fn cpu_percent(before: CpuReading, now: CpuReading) -> Option<f64> {
    let wall_ns = now.at.checked_duration_since(before.at)?.as_nanos() as f64;
    // The counter starts again from zero when the container restarts.
    let used_ns = now.total_ns.checked_sub(before.total_ns)? as f64;
    (wall_ns > 0.0).then(|| (used_ns / wall_ns * 1000.0).round() / 10.0)
}

/// Memory without the page cache Linux can drop at any time, as `docker stats` reports it.
fn used_memory_bytes(memory: &MemoryStats) -> Option<u64> {
    let usage = memory.usage?;
    let cache = match memory.stats {
        Some(MemoryStatsStats::V1(v1)) => v1.total_inactive_file,
        Some(MemoryStatsStats::V2(v2)) => v2.inactive_file,
        None => 0,
    };
    Some(if cache < usage { usage - cache } else { usage })
}

async fn read_usage(client: &DockerClient, id: &str) -> Option<UsageReading> {
    let options = StatsOptions {
        stream: false,
        one_shot: true,
    };
    let mut stream = client.docker().stats(id, Some(options));
    let stats = tokio::time::timeout(CONTAINER_STATS_TIMEOUT, stream.next())
        .await
        .ok()??
        .ok()?;
    let to_mb = |bytes: u64| (bytes as f64 / BYTES_PER_MB * 10.0).round() / 10.0;
    Some(UsageReading {
        cpu: CpuReading {
            at: Instant::now(),
            total_ns: stats.cpu_stats.cpu_usage.total_usage,
        },
        memory_mb: used_memory_bytes(&stats.memory_stats).map(to_mb),
        memory_limit_mb: stats.memory_stats.limit.map(to_mb),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn reading(at: Instant, total_ns: u64, memory_mb: f64) -> UsageReading {
        UsageReading {
            cpu: CpuReading { at, total_ns },
            memory_mb: Some(memory_mb),
            memory_limit_mb: Some(1024.0),
        }
    }

    #[test]
    fn cpu_percent_uses_one_core_as_100_and_ignores_counter_resets() {
        let start = Instant::now();
        let before = CpuReading {
            at: start,
            total_ns: 1_000_000_000,
        };
        let later = |total_ns| CpuReading {
            at: start + Duration::from_secs(2),
            total_ns,
        };
        assert_eq!(cpu_percent(before, later(4_000_000_000)), Some(150.0));
        assert_eq!(cpu_percent(before, later(1_000_000_000)), Some(0.0));
        assert_eq!(cpu_percent(before, later(5)), None);
        assert_eq!(cpu_percent(before, before), None);
    }

    #[test]
    fn first_reading_has_memory_only_and_stopped_containers_are_forgotten() {
        let start = Instant::now();
        let mut sampler = ContainerStatsSampler::default();
        sampler.record(vec![
            ("a".to_string(), Some(reading(start, 0, 64.0))),
            ("b".to_string(), Some(reading(start, 0, 32.0))),
        ]);
        assert_eq!(sampler.latest["a"].cpu_pct, None);
        assert_eq!(sampler.latest["a"].memory_mb, Some(64.0));

        let next = start + Duration::from_secs(6);
        sampler.record(vec![
            ("a".to_string(), Some(reading(next, 600_000_000, 65.0))),
            ("b".to_string(), None),
        ]);
        assert_eq!(sampler.latest["a"].cpu_pct, Some(10.0));
        assert!(!sampler.latest.contains_key("b"));
        assert!(!sampler.previous.contains_key("b"));
    }

    #[tokio::test]
    async fn no_client_or_no_containers_clears_everything() {
        let mut sampler = ContainerStatsSampler::default();
        sampler.record(vec![(
            "a".to_string(),
            Some(reading(Instant::now(), 0, 64.0)),
        )]);
        assert_eq!(sampler.fill(None, &mut []).await, 0.0);
        assert!(sampler.latest.is_empty());
    }

    #[tokio::test]
    #[ignore = "requires the running Keel engine and KEEL_TEST_BUSY_CONTAINER set to a container ID"]
    async fn live_reads_cpu_and_memory_of_a_busy_container() {
        let id = std::env::var("KEEL_TEST_BUSY_CONTAINER").expect("container ID");
        let config = crate::docker::DockerClientConfig::with_pipe("//./pipe/keel_docker_engine")
            .with_engine_mode(crate::contracts::EngineMode::KeelIsolated);
        let client = DockerClient::connect_and_ping(config)
            .await
            .expect("engine");
        let mut sampler = ContainerStatsSampler::default();
        let mut usage = vec![ContainerUsage {
            id,
            ..ContainerUsage::default()
        }];
        let total = sampler.fill(Some(&client), &mut usage).await;
        assert!(total > 0.0, "{usage:?}");
        tokio::time::sleep(CONTAINER_STATS_INTERVAL).await;
        sampler.fill(Some(&client), &mut usage).await;
        // One endless loop keeps one core busy.
        let cpu = usage[0].cpu_pct.expect("CPU after two readings");
        assert!((60.0..130.0).contains(&cpu), "{usage:?}");
    }
}
