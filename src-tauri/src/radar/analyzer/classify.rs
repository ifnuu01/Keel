use super::{
    classify_ai_mcp, classify_is_web_service, detect_dev_framework, is_package_runner_wrapper,
    is_shell_wrapper_exe, AiMcpMatch, RadarScanInput, RawProcess,
};
use crate::contracts::{
    ContainerState, DevRadarReport, RadarMcpProcess, RadarPortEntry, RadarServiceEntry, RadarSource,
};
use std::collections::{HashMap, HashSet};

pub(super) fn has_ancestor(
    pid: u32,
    candidate_ancestor: u32,
    ppid_map: &HashMap<u32, u32>,
) -> bool {
    let mut curr = pid;
    for _ in 0..8 {
        let Some(&parent) = ppid_map.get(&curr) else {
            return false;
        };
        if parent == 0 || parent == curr {
            return false;
        }
        if parent == candidate_ancestor {
            return true;
        }
        curr = parent;
    }
    false
}

pub(super) fn extract_source_ai_mcp(
    processes: &[RawProcess],
    live_pids: &HashSet<u32>,
    source: RadarSource,
) -> Vec<RadarMcpProcess> {
    struct Candidate<'a> {
        proc_item: &'a RawProcess,
        matched: AiMcpMatch,
        is_shell_wrapper: bool,
        is_pkg_wrapper: bool,
    }

    let ppid_map: HashMap<u32, u32> = processes.iter().map(|p| (p.pid, p.ppid)).collect();

    let candidates: Vec<Candidate<'_>> = processes
        .iter()
        .filter_map(|proc_item| {
            let matched =
                classify_ai_mcp(&proc_item.name, &proc_item.command, proc_item.is_protected)?;
            let is_shell_wrapper = is_shell_wrapper_exe(&proc_item.name);
            let is_pkg_wrapper =
                !is_shell_wrapper && is_package_runner_wrapper(&proc_item.name, &proc_item.command);
            Some(Candidate {
                proc_item,
                matched,
                is_shell_wrapper,
                is_pkg_wrapper,
            })
        })
        .collect();

    let non_wrappers: Vec<&Candidate<'_>> = candidates
        .iter()
        .filter(|c| !c.is_shell_wrapper && !c.is_pkg_wrapper)
        .collect();

    let mut out = Vec::new();
    for cand in &candidates {
        if cand.is_shell_wrapper {
            let has_worker_descendant = non_wrappers
                .iter()
                .any(|worker| has_ancestor(worker.proc_item.pid, cand.proc_item.pid, &ppid_map));
            let has_matching_worker = candidates.iter().any(|other| {
                !other.is_shell_wrapper
                    && other.proc_item.pid != cand.proc_item.pid
                    && other.matched.display_label == cand.matched.display_label
            });

            if has_worker_descendant || has_matching_worker {
                continue;
            }
        }

        if cand.is_pkg_wrapper {
            let has_worker_descendant = non_wrappers
                .iter()
                .any(|worker| has_ancestor(worker.proc_item.pid, cand.proc_item.pid, &ppid_map));
            if has_worker_descendant {
                continue;
            }
        }

        let orphaned = is_parent_orphaned(cand.proc_item.ppid, live_pids, source);
        out.push(RadarMcpProcess {
            pid: cand.proc_item.pid,
            ppid: cand.proc_item.ppid,
            name: cand.proc_item.name.clone(),
            command: cand.proc_item.command.clone(),
            memory_mb: round_1dp(cand.proc_item.memory_mb),
            orphaned,
            process_start_time: cand.proc_item.process_start_time,
        });
    }

    out
}

fn is_docker_port_proxy(source: RadarSource, pid: u32, process_name: &str, command: &str) -> bool {
    let stem = process_name
        .rsplit(['/', '\\'])
        .next()
        .unwrap_or(process_name)
        .trim()
        .to_ascii_lowercase();
    let lower_cmd = command.to_ascii_lowercase();

    match source {
        RadarSource::Wsl2 => {
            pid == 0
                || matches!(
                    stem.as_str(),
                    "docker-proxy"
                        | "dockerd"
                        | "rootlesskit"
                        | "slirp4netns"
                        | "vpnkit"
                        | "wsl2-process"
                )
                || lower_cmd.contains("docker-proxy")
        }
        RadarSource::Host => matches!(
            stem.as_str(),
            "wslrelay"
                | "wslrelay.exe"
                | "com.docker.backend"
                | "com.docker.backend.exe"
                | "vpnkit"
                | "vpnkit.exe"
                | "docker-proxy"
                | "docker-proxy.exe"
        ),
        RadarSource::Docker => false,
    }
}

/// Correlate Host, WSL2, and Docker probes into a unified `DevRadarReport`.
#[allow(
    clippy::needless_pass_by_value,
    reason = "consumes full RadarScanInput scan snapshot"
)]
pub fn analyze(input: RadarScanInput) -> DevRadarReport {
    let host_proc_map: HashMap<u32, &RawProcess> =
        input.host_processes.iter().map(|p| (p.pid, p)).collect();
    let wsl_proc_map: HashMap<u32, &RawProcess> =
        input.wsl_processes.iter().map(|p| (p.pid, p)).collect();

    // Ports actively published by running/restarting Docker containers so their own
    // internal proxy sockets (`docker-proxy`, `wslrelay.exe`, anonymous WSL2 `pid=0`)
    // are deduplicated rather than flagged as false self-conflicts.
    let docker_published_ports: HashSet<u16> = input
        .docker_containers
        .iter()
        .filter(|c| {
            matches!(
                c.state,
                ContainerState::Running | ContainerState::Restarting
            )
        })
        .flat_map(|c| c.ports.iter())
        .filter_map(|b| b.host_port)
        .filter(|&port| port != 0)
        .collect();

    let mut ports: Vec<RadarPortEntry> = Vec::new();
    let mut seen_port_owners: HashSet<(u8, u32, String, u16)> = HashSet::new();

    // 1. Host sockets
    for sock in &input.host_sockets {
        if sock.local_port == 0 {
            continue;
        }
        let owner_key = (0u8, sock.pid, String::new(), sock.local_port);
        if !seen_port_owners.insert(owner_key) {
            continue;
        }

        let proc_meta = host_proc_map.get(&sock.pid).copied();
        let (process_name, command, is_protected, start_time) = match proc_meta {
            Some(p) => (
                p.name.clone(),
                p.command.clone(),
                p.is_protected,
                p.process_start_time,
            ),
            None => (
                String::from("System (Protected)"),
                String::from("System (Protected)"),
                true,
                None,
            ),
        };

        if docker_published_ports.contains(&sock.local_port)
            && is_docker_port_proxy(RadarSource::Host, sock.pid, &process_name, &command)
        {
            continue;
        }

        let is_web_service =
            classify_is_web_service(sock.local_port, &process_name, &command, is_protected);

        ports.push(RadarPortEntry {
            pid: sock.pid,
            process_name,
            source: RadarSource::Host,
            local_address: sock.local_address.clone(),
            local_port: sock.local_port,
            protocol: sock.protocol.clone(),
            command,
            is_web_service,
            is_protected,
            conflict: false,
            container_id: None,
            process_start_time: start_time,
        });
    }

    // 2. WSL2 sockets
    for sock in &input.wsl_sockets {
        if sock.local_port == 0 {
            continue;
        }
        let owner_key = (1u8, sock.pid, String::new(), sock.local_port);
        if !seen_port_owners.insert(owner_key) {
            continue;
        }

        let proc_meta = wsl_proc_map.get(&sock.pid).copied();
        let (process_name, command, is_protected, start_time) = match proc_meta {
            Some(p) => (
                p.name.clone(),
                p.command.clone(),
                p.is_protected,
                p.process_start_time,
            ),
            None => (
                String::from("wsl2-process"),
                String::from("WSL2 listener"),
                false,
                None,
            ),
        };

        if docker_published_ports.contains(&sock.local_port)
            && is_docker_port_proxy(RadarSource::Wsl2, sock.pid, &process_name, &command)
        {
            continue;
        }

        let is_web_service =
            classify_is_web_service(sock.local_port, &process_name, &command, is_protected);

        ports.push(RadarPortEntry {
            pid: sock.pid,
            process_name,
            source: RadarSource::Wsl2,
            local_address: sock.local_address.clone(),
            local_port: sock.local_port,
            protocol: sock.protocol.clone(),
            command,
            is_web_service,
            is_protected,
            conflict: false,
            container_id: None,
            process_start_time: start_time,
        });
    }

    // 3. Docker container published ports
    for container in &input.docker_containers {
        if !matches!(
            container.state,
            ContainerState::Running | ContainerState::Restarting
        ) {
            continue;
        }

        for binding in &container.ports {
            let Some(host_port) = binding.host_port else {
                continue;
            };
            if host_port == 0 {
                continue;
            }
            let owner_key = (2u8, 0u32, container.id.clone(), host_port);
            if !seen_port_owners.insert(owner_key) {
                continue;
            }

            let is_web_service =
                classify_is_web_service(host_port, &container.name, &container.image, false);

            ports.push(RadarPortEntry {
                pid: 0,
                process_name: container.name.clone(),
                source: RadarSource::Docker,
                local_address: if binding.host_ip.trim().is_empty() {
                    String::from("0.0.0.0")
                } else {
                    binding.host_ip.clone()
                },
                local_port: host_port,
                protocol: if binding.protocol.trim().is_empty() {
                    String::from("tcp")
                } else {
                    binding.protocol.clone()
                },
                command: container.image.clone(),
                is_web_service,
                is_protected: false,
                conflict: false,
                container_id: Some(container.id.clone()),
                process_start_time: None,
            });
        }
    }

    // 4. Flag port collisions (two or more distinct owners claiming the same local_port)
    let mut port_counts: HashMap<u16, usize> = HashMap::new();
    for entry in &ports {
        *port_counts.entry(entry.local_port).or_insert(0) += 1;
    }

    let mut conflicted_ports: HashSet<u16> = HashSet::new();
    for entry in &mut ports {
        if port_counts.get(&entry.local_port).copied().unwrap_or(0) > 1 {
            entry.conflict = true;
            conflicted_ports.insert(entry.local_port);
        }
    }
    let conflict_count = conflicted_ports.len() as u32;

    // Sort ports: conflicts first, then ascending port number, then source order
    ports.sort_by(|a, b| {
        b.conflict
            .cmp(&a.conflict)
            .then_with(|| a.local_port.cmp(&b.local_port))
            .then_with(|| source_rank(a.source).cmp(&source_rank(b.source)))
            .then_with(|| a.process_name.cmp(&b.process_name))
    });

    // 5. Extract Dev Services from Host & WSL2 ports
    let mut services: Vec<RadarServiceEntry> = Vec::new();
    let mut seen_service_keys: HashSet<(u8, u32, u16)> = HashSet::new();

    for entry in &ports {
        if entry.source == RadarSource::Docker || entry.is_protected {
            continue;
        }
        let Some(framework) =
            detect_dev_framework(&entry.process_name, &entry.command, entry.local_port)
        else {
            continue;
        };
        let key = (source_rank(entry.source), entry.pid, entry.local_port);
        if !seen_service_keys.insert(key) {
            continue;
        }

        let memory_mb = match entry.source {
            RadarSource::Host => host_proc_map
                .get(&entry.pid)
                .map_or(0.0, |p| round_1dp(p.memory_mb)),
            RadarSource::Wsl2 => wsl_proc_map
                .get(&entry.pid)
                .map_or(0.0, |p| round_1dp(p.memory_mb)),
            RadarSource::Docker => 0.0,
        };

        services.push(RadarServiceEntry {
            pid: entry.pid,
            name: entry.process_name.clone(),
            framework,
            port: entry.local_port,
            memory_mb,
            url: format!("http://localhost:{}", entry.local_port),
            source: entry.source,
            process_start_time: entry.process_start_time,
        });
    }

    services.sort_by(|a, b| a.port.cmp(&b.port).then_with(|| a.name.cmp(&b.name)));

    // 6. Extract AI & MCP Processes + Orphan PPID detection (with wrapper deduplication)
    let host_live_pids: HashSet<u32> = input.host_processes.iter().map(|p| p.pid).collect();
    let wsl_live_pids: HashSet<u32> = input.wsl_processes.iter().map(|p| p.pid).collect();

    let mut mcp_processes: Vec<RadarMcpProcess> =
        extract_source_ai_mcp(&input.host_processes, &host_live_pids, RadarSource::Host);
    mcp_processes.extend(extract_source_ai_mcp(
        &input.wsl_processes,
        &wsl_live_pids,
        RadarSource::Wsl2,
    ));

    // Sort MCP processes: orphans first, then highest RAM first
    mcp_processes.sort_by(|a, b| {
        b.orphaned
            .cmp(&a.orphaned)
            .then_with(|| b.memory_mb.total_cmp(&a.memory_mb))
            .then_with(|| a.pid.cmp(&b.pid))
    });

    let orphan_count = mcp_processes.iter().filter(|m| m.orphaned).count() as u32;
    let orphan_ram_mb = round_1dp(
        mcp_processes
            .iter()
            .filter(|m| m.orphaned)
            .map(|m| m.memory_mb)
            .sum(),
    );

    DevRadarReport {
        scanned_at: input.scanned_at,
        wsl_online: input.wsl_online,
        ports,
        services,
        mcp_processes,
        conflict_count,
        orphan_count,
        orphan_ram_mb,
    }
}

/// A process is orphaned if its parent PID has exited (not in `live_pids`) or was reparented to init (`0` or `1` in WSL2).
pub fn is_parent_orphaned(ppid: u32, live_pids: &HashSet<u32>, source: RadarSource) -> bool {
    if ppid == 0 {
        return true;
    }
    if source == RadarSource::Wsl2 && ppid == 1 {
        return true;
    }
    !live_pids.contains(&ppid)
}

pub(super) fn source_rank(source: RadarSource) -> u8 {
    match source {
        RadarSource::Docker => 0,
        RadarSource::Host => 1,
        RadarSource::Wsl2 => 2,
    }
}

pub(super) fn round_1dp(val: f64) -> f64 {
    (val * 10.0).round() / 10.0
}
