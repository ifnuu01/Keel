use crate::contracts::{KeelError, KeelResult, RadarSource};
use crate::radar::analyzer::{RawProcess, RawSocket};
use crate::state::KEEL_WSL_DISTRO;
use crate::wsl::CommandRunner;
use std::net::{Ipv4Addr, Ipv6Addr};

/// Result of an on-demand WSL2 socket & process probe.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct WslProbeResult {
    pub wsl_online: bool,
    pub distro: Option<String>,
    pub sockets: Vec<RawSocket>,
    pub processes: Vec<RawProcess>,
}

/// Probe running WSL2 distros for listening sockets (`ss` / `/proc/net`) and processes.
/// Never fails if WSL2 is stopped or uninstalled — returns `wsl_online: false` cleanly.
pub fn probe_wsl(runner: &dyn CommandRunner) -> WslProbeResult {
    let running_distros = match runner.run("wsl.exe", &["-l", "-q", "--running"]) {
        Ok(out) if out.success => parse_running_distros(&out.stdout),
        _ => return WslProbeResult::default(),
    };

    let Some(distro) = select_target_distro(&running_distros) else {
        return WslProbeResult::default();
    };

    let sockets = probe_wsl_sockets(runner, &distro);
    let processes = probe_wsl_processes(runner, &distro);

    WslProbeResult {
        wsl_online: true,
        distro: Some(distro),
        sockets,
        processes,
    }
}

/// Parse `wsl.exe -l -q --running` stdout into non-empty distro names.
pub fn parse_running_distros(stdout: &str) -> Vec<String> {
    stdout
        .lines()
        .map(|line| line.trim().trim_matches('\0'))
        .filter(|line| !line.is_empty())
        .filter(|line| !line.starts_with("Windows Subsystem for Linux"))
        .map(String::from)
        .collect()
}

/// Prefer `keel-wsl` when running; otherwise pick the first active distro.
pub fn select_target_distro(running: &[String]) -> Option<String> {
    if let Some(keel) = running
        .iter()
        .find(|d| d.eq_ignore_ascii_case(KEEL_WSL_DISTRO))
    {
        return Some(keel.clone());
    }
    running.first().cloned()
}

fn probe_wsl_sockets(runner: &dyn CommandRunner, distro: &str) -> Vec<RawSocket> {
    if let Ok(out) = runner.run("wsl.exe", &["-d", distro, "--", "ss", "-tlnpH"]) {
        if out.success {
            return parse_ss_tlnp(&out.stdout);
        }
    }

    // Fallback: read /proc/net/tcp and /proc/net/tcp6 directly when `ss` is absent
    let mut sockets = Vec::new();
    if let Ok(out) = runner.run("wsl.exe", &["-d", distro, "--", "cat", "/proc/net/tcp"]) {
        if out.success {
            sockets.extend(parse_proc_net_tcp(&out.stdout, false));
        }
    }
    if let Ok(out) = runner.run("wsl.exe", &["-d", distro, "--", "cat", "/proc/net/tcp6"]) {
        if out.success {
            sockets.extend(parse_proc_net_tcp(&out.stdout, true));
        }
    }
    sockets
}

fn probe_wsl_processes(runner: &dyn CommandRunner, distro: &str) -> Vec<RawProcess> {
    let args = [
        "-d",
        distro,
        "--",
        "ps",
        "-eo",
        "pid,ppid,rss,comm,args",
        "--no-headers",
    ];
    match runner.run("wsl.exe", &args) {
        Ok(out) if out.success => parse_ps_output(&out.stdout),
        _ => Vec::new(),
    }
}

/// Parse `ss -tlnp` / `ss -tlnpH` output into `RawSocket` records.
pub fn parse_ss_tlnp(stdout: &str) -> Vec<RawSocket> {
    let mut sockets = Vec::new();

    for line in stdout.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() || trimmed.starts_with("State") {
            continue;
        }

        let cols: Vec<&str> = trimmed.split_whitespace().collect();
        if cols.len() < 5 {
            continue;
        }

        // Format: LISTEN 0 511 127.0.0.1:5173 0.0.0.0:* users:(("node",pid=1234,fd=21))
        let state = cols[0];
        if !state.eq_ignore_ascii_case("LISTEN") {
            continue;
        }

        let local_endpoint = cols[3];
        let Some((addr, port, is_v6)) = split_endpoint(local_endpoint) else {
            continue;
        };

        let pid = extract_ss_pid(trimmed).unwrap_or(0);
        sockets.push(RawSocket {
            pid,
            local_address: addr,
            local_port: port,
            protocol: if is_v6 {
                String::from("tcp6")
            } else {
                String::from("tcp")
            },
            source: RadarSource::Wsl2,
        });
    }

    sockets
}

fn split_endpoint(endpoint: &str) -> Option<(String, u16, bool)> {
    let clean = endpoint.trim();
    if let Some(rest) = clean.strip_prefix('[') {
        let (addr_part, port_part) = rest.rsplit_once("]:")?;
        let port = port_part.parse::<u16>().ok()?;
        let normalized = addr_part.split('%').next().unwrap_or(addr_part).to_string();
        return Some((normalized, port, true));
    }

    let (addr_part, port_part) = clean.rsplit_once(':')?;
    let port = port_part.parse::<u16>().ok()?;
    let is_v6 = addr_part.contains(':');
    let addr = if addr_part == "*" {
        String::from("0.0.0.0")
    } else {
        addr_part.to_string()
    };
    Some((addr, port, is_v6))
}

fn extract_ss_pid(line: &str) -> Option<u32> {
    let marker = "pid=";
    let start = line.find(marker)? + marker.len();
    let tail = &line[start..];
    let digits: String = tail.chars().take_while(char::is_ascii_digit).collect();
    digits.parse::<u32>().ok()
}

/// Parse Linux `/proc/net/tcp` or `/proc/net/tcp6` for `0A` (`TCP_LISTEN`) sockets.
pub fn parse_proc_net_tcp(content: &str, is_v6: bool) -> Vec<RawSocket> {
    let mut sockets = Vec::new();

    for line in content.lines().skip(1) {
        let cols: Vec<&str> = line.split_whitespace().collect();
        if cols.len() < 4 {
            continue;
        }
        // State 0A == TCP_LISTEN
        if !cols[3].eq_ignore_ascii_case("0A") {
            continue;
        }

        let Some((hex_addr, hex_port)) = cols[1].split_once(':') else {
            continue;
        };
        let Ok(port) = u16::from_str_radix(hex_port, 16) else {
            continue;
        };
        if port == 0 {
            continue;
        }

        let addr = if is_v6 {
            decode_proc_ipv6(hex_addr).unwrap_or_else(|| String::from("::"))
        } else {
            decode_proc_ipv4(hex_addr).unwrap_or_else(|| String::from("0.0.0.0"))
        };

        sockets.push(RawSocket {
            pid: 0,
            local_address: addr,
            local_port: port,
            protocol: if is_v6 {
                String::from("tcp6")
            } else {
                String::from("tcp")
            },
            source: RadarSource::Wsl2,
        });
    }

    sockets
}

fn decode_proc_ipv4(hex: &str) -> Option<String> {
    let raw = u32::from_str_radix(hex, 16).ok()?;
    let addr = Ipv4Addr::from(raw.to_le_bytes());
    Some(addr.to_string())
}

fn decode_proc_ipv6(hex: &str) -> Option<String> {
    if hex.len() != 32 {
        return None;
    }
    let mut bytes = [0u8; 16];
    for chunk_idx in 0..4 {
        let slice = &hex[chunk_idx * 8..(chunk_idx + 1) * 8];
        let word = u32::from_str_radix(slice, 16).ok()?;
        let le = word.to_le_bytes();
        bytes[chunk_idx * 4..chunk_idx * 4 + 4].copy_from_slice(&le);
    }
    Some(Ipv6Addr::from(bytes).to_string())
}

/// Parse `ps -eo pid,ppid,rss,comm,args --no-headers` output into `RawProcess` records.
pub fn parse_ps_output(stdout: &str) -> Vec<RawProcess> {
    let mut processes = Vec::new();

    for line in stdout.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }

        let mut parts = trimmed.splitn(5, char::is_whitespace);
        let Some(pid_str) = parts.next() else {
            continue;
        };
        let rest_after_pid = parts.collect::<Vec<_>>().join(" ");
        let mut iter = rest_after_pid.split_whitespace();
        let Some(ppid_str) = iter.next() else {
            continue;
        };
        let Some(rss_str) = iter.next() else {
            continue;
        };
        let Some(comm) = iter.next() else {
            continue;
        };
        let args: String = iter.collect::<Vec<_>>().join(" ");

        let Ok(pid) = pid_str.parse::<u32>() else {
            continue;
        };
        let Ok(ppid) = ppid_str.parse::<u32>() else {
            continue;
        };
        let rss_kb = rss_str.parse::<f64>().unwrap_or(0.0);
        let memory_mb = rss_kb / 1024.0;
        let is_protected = pid <= 1;

        processes.push(RawProcess {
            pid,
            ppid,
            name: comm.to_string(),
            command: if args.is_empty() {
                comm.to_string()
            } else {
                args
            },
            memory_mb,
            is_protected,
            process_start_time: None,
            source: RadarSource::Wsl2,
        });
    }

    processes
}

/// Safely terminate a WSL2 process after verifying its PID & command name still match.
pub fn terminate_wsl_process(
    runner: &dyn CommandRunner,
    pid: u32,
    expected_name: &str,
) -> KeelResult<()> {
    if pid <= 1 {
        return Err(KeelError::new(
            "PROTECTED_PROCESS",
            format!("WSL2 PID {pid} is a protected init process and cannot be terminated."),
        ));
    }

    let running = runner
        .run("wsl.exe", &["-l", "-q", "--running"])
        .map_or_default(|out| {
            if out.success {
                parse_running_distros(&out.stdout)
            } else {
                Vec::new()
            }
        });

    let Some(distro) = select_target_distro(&running) else {
        return Err(KeelError::new(
            "WSL_OFFLINE",
            "WSL2 is currently offline; cannot terminate WSL2 process.",
        ));
    };

    let pid_str = pid.to_string();
    let verify_out = runner.run(
        "wsl.exe",
        &["-d", &distro, "--", "ps", "-p", &pid_str, "-o", "comm="],
    )?;

    let actual_comm = verify_out.stdout.trim();
    if !verify_out.success || actual_comm.is_empty() {
        return Err(KeelError::new(
            "PROCESS_NOT_FOUND",
            format!("WSL2 process PID {pid} is no longer running."),
        ));
    }

    let expected_clean = expected_name.trim().to_ascii_lowercase();
    let actual_clean = actual_comm.to_ascii_lowercase();
    if !expected_clean.is_empty()
        && !actual_clean.contains(&expected_clean)
        && !expected_clean.contains(&actual_clean)
    {
        return Err(KeelError::with_detail(
            "PROCESS_CHANGED",
            format!("WSL2 PID {pid} changed since last scan; termination aborted."),
            format!("expected={expected_clean}, actual={actual_clean}"),
        ));
    }

    let kill_out = runner.run("wsl.exe", &["-d", &distro, "--", "kill", "-TERM", &pid_str])?;
    if !kill_out.success {
        return Err(KeelError::with_detail(
            "WSL_KILL_FAILED",
            format!("Failed to terminate WSL2 PID {pid}."),
            kill_out.stderr.trim().to_string(),
        ));
    }

    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::wsl::CommandOutput;

    struct MockRunner {
        online: bool,
        ss_out: String,
        ps_out: String,
    }

    impl CommandRunner for MockRunner {
        fn run(&self, _program: &str, args: &[&str]) -> KeelResult<CommandOutput> {
            if args.contains(&"--running") {
                return Ok(CommandOutput {
                    status_code: Some(0),
                    success: self.online,
                    stdout: if self.online {
                        String::from("keel-wsl\nUbuntu\n")
                    } else {
                        String::new()
                    },
                    stderr: String::new(),
                });
            }
            if args.contains(&"ss") {
                return Ok(CommandOutput {
                    status_code: Some(0),
                    success: true,
                    stdout: self.ss_out.clone(),
                    stderr: String::new(),
                });
            }
            if args.contains(&"ps") {
                return Ok(CommandOutput {
                    status_code: Some(0),
                    success: true,
                    stdout: self.ps_out.clone(),
                    stderr: String::new(),
                });
            }
            Ok(CommandOutput {
                status_code: Some(1),
                success: false,
                stdout: String::new(),
                stderr: String::new(),
            })
        }
    }

    #[test]
    fn probe_wsl_returns_offline_cleanly_when_stopped() {
        let runner = MockRunner {
            online: false,
            ss_out: String::new(),
            ps_out: String::new(),
        };
        let res = probe_wsl(&runner);
        assert!(!res.wsl_online);
        assert_eq!(res.sockets, []);
        assert_eq!(res.processes, []);
    }

    #[test]
    fn parse_ss_tlnp_extracts_ipv4_ipv6_and_pid() {
        let sample = "\
LISTEN 0 511 127.0.0.1:5173 0.0.0.0:* users:((\"node\",pid=2410,fd=21))
LISTEN 0 128 [::1]:8000 [::]:* users:((\"uvicorn\",pid=3312,fd=7))
ESTAB  0 0   127.0.0.1:5173 127.0.0.1:49201 users:((\"node\",pid=2410,fd=22))
";
        let sockets = parse_ss_tlnp(sample);
        assert_eq!(sockets.len(), 2);
        assert_eq!(sockets[0].local_address, "127.0.0.1");
        assert_eq!(sockets[0].local_port, 5173);
        assert_eq!(sockets[0].pid, 2410);
        assert_eq!(sockets[0].protocol, "tcp");
        assert_eq!(sockets[1].local_address, "::1");
        assert_eq!(sockets[1].local_port, 8000);
        assert_eq!(sockets[1].pid, 3312);
        assert_eq!(sockets[1].protocol, "tcp6");
    }

    #[test]
    fn parse_proc_net_tcp_extracts_listen_rows_only() {
        let sample = "\
  sl  local_address rem_address   st tx_queue rx_queue tr tm->when retrnsmt   uid  timeout inode
   0: 0100007F:1538 00000000:0000 0A 00000000:00000000 00:00000000 00000000   1000        0 12345
   1: 0100007F:0BB8 0100007F:C350 01 00000000:00000000 00:00000000 00000000   1000        0 12346
";
        let sockets = parse_proc_net_tcp(sample, false);
        assert_eq!(sockets.len(), 1);
        assert_eq!(sockets[0].local_address, "127.0.0.1");
        assert_eq!(sockets[0].local_port, 5432);
    }

    #[test]
    fn parse_ps_output_extracts_pid_ppid_memory_and_args() {
        let sample = "\
 2410  1020 92160 node node /workspace/node_modules/.bin/vite --port 5173
 3312     1 65536 python3 python3 -m uvicorn app.main:app --port 8000
";
        let procs = parse_ps_output(sample);
        assert_eq!(procs.len(), 2);
        assert_eq!(procs[0].pid, 2410);
        assert_eq!(procs[0].ppid, 1020);
        assert!((procs[0].memory_mb - 90.0).abs() < 0.01);
        assert_eq!(procs[0].name, "node");
        assert!(procs[0].command.contains("vite"));
    }
}
