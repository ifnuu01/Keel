mod classify;
mod rules;

pub use classify::*;
pub use rules::*;

use crate::contracts::{ContainerSummary, RadarSource};

/// Raw TCP listening socket collected by a host or WSL2 probe.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RawSocket {
    pub pid: u32,
    pub local_address: String,
    pub local_port: u16,
    pub protocol: String,
    pub source: RadarSource,
}

/// Raw OS process metadata collected by a host or WSL2 probe.
#[derive(Debug, Clone, PartialEq)]
pub struct RawProcess {
    pub pid: u32,
    pub ppid: u32,
    pub name: String,
    pub command: String,
    pub memory_mb: f64,
    pub is_protected: bool,
    pub process_start_time: Option<u64>,
    pub source: RadarSource,
}

/// Aggregated inputs for pure, deterministic Dev Radar analysis.
#[derive(Debug, Clone, Default)]
pub struct RadarScanInput {
    pub scanned_at: i64,
    pub wsl_online: bool,
    pub host_sockets: Vec<RawSocket>,
    pub host_processes: Vec<RawProcess>,
    pub wsl_sockets: Vec<RawSocket>,
    pub wsl_processes: Vec<RawProcess>,
    pub docker_containers: Vec<ContainerSummary>,
}

#[cfg(test)]
mod tests;
