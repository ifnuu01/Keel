use super::*;
use crate::contracts::{ContainerState, PortBinding};

fn sample_docker_container(
    id: &str,
    name: &str,
    image: &str,
    host_port: u16,
    container_port: u16,
) -> ContainerSummary {
    ContainerSummary {
        id: id.to_string(),
        name: name.to_string(),
        image: image.to_string(),
        state: ContainerState::Running,
        status: String::from("Up 2 hours"),
        compose_project: Some(String::from("keel-dev")),
        compose_service: Some(name.to_string()),
        ports: vec![PortBinding {
            host_ip: String::from("0.0.0.0"),
            host_port: Some(host_port),
            container_port,
            protocol: String::from("tcp"),
        }],
        created_at: 1_764_670_000,
        cpu_pct: Some(0.5),
        memory_mb: Some(128.0),
        networks: vec![String::from("bridge")],
    }
}

#[test]
fn flags_port_5432_collision_between_host_and_docker() {
    let input = RadarScanInput {
        scanned_at: 1_764_670_000,
        wsl_online: true,
        host_sockets: vec![RawSocket {
            pid: 4120,
            local_address: String::from("127.0.0.1"),
            local_port: 5432,
            protocol: String::from("tcp"),
            source: RadarSource::Host,
        }],
        host_processes: vec![RawProcess {
            pid: 4120,
            ppid: 100,
            name: String::from("postgres.exe"),
            command: String::from(r"C:\Program Files\PostgreSQL\16\bin\postgres.exe"),
            memory_mb: 142.5,
            is_protected: false,
            process_start_time: Some(999_001),
            source: RadarSource::Host,
        }],
        docker_containers: vec![sample_docker_container(
            "ctr-pg-1",
            "keel-postgres",
            "postgres:16-alpine",
            5432,
            5432,
        )],
        ..RadarScanInput::default()
    };

    let report = analyze(input);
    assert_eq!(report.conflict_count, 1);
    assert_eq!(report.ports.len(), 2);
    assert!(report.ports.iter().all(|p| p.conflict));
    assert!(report.ports.iter().all(|p| !p.is_web_service));

    let docker_row = report
        .ports
        .iter()
        .find(|p| p.source == RadarSource::Docker);
    assert!(docker_row.is_some());
    if let Some(row) = docker_row {
        assert_eq!(row.container_id.as_deref(), Some("ctr-pg-1"));
        assert_eq!(row.local_port, 5432);
    }
}

#[test]
fn dual_stack_same_pid_is_not_flagged_as_conflict() {
    let input = RadarScanInput {
        scanned_at: 1_764_670_000,
        wsl_online: false,
        host_sockets: vec![
            RawSocket {
                pid: 8800,
                local_address: String::from("127.0.0.1"),
                local_port: 5173,
                protocol: String::from("tcp"),
                source: RadarSource::Host,
            },
            RawSocket {
                pid: 8800,
                local_address: String::from("::1"),
                local_port: 5173,
                protocol: String::from("tcp6"),
                source: RadarSource::Host,
            },
        ],
        host_processes: vec![RawProcess {
            pid: 8800,
            ppid: 1000,
            name: String::from("node.exe"),
            command: String::from("node node_modules/vite/bin/vite.js --port 5173"),
            memory_mb: 118.4,
            is_protected: false,
            process_start_time: Some(777),
            source: RadarSource::Host,
        }],
        ..RadarScanInput::default()
    };

    let report = analyze(input);
    assert_eq!(report.conflict_count, 0);
    assert_eq!(report.ports.len(), 1);
    assert!(!report.ports[0].conflict);
    assert!(report.ports[0].is_web_service);
    assert_eq!(report.services.len(), 1);
    assert_eq!(report.services[0].framework, "Vite");
    assert_eq!(report.services[0].url, "http://localhost:5173");
}

#[test]
fn classifies_http_web_services_vs_raw_db_sockets_accurately() {
    assert!(classify_is_web_service(5173, "node.exe", "vite dev", false));
    assert!(classify_is_web_service(3000, "node.exe", "next dev", false));
    assert!(classify_is_web_service(
        8080,
        "nginx",
        "nginx:alpine",
        false
    ));
    assert!(classify_is_web_service(
        8000,
        "python.exe",
        "uvicorn app:app",
        false
    ));

    // Raw DB / TCP / protected sockets must NEVER be classified as web services
    assert!(!classify_is_web_service(
        5432,
        "postgres.exe",
        "postgres:16",
        false
    ));
    assert!(!classify_is_web_service(
        6379,
        "redis-server",
        "redis:7-alpine",
        false
    ));
    assert!(!classify_is_web_service(
        3306,
        "mysqld.exe",
        "mysql:8",
        false
    ));
    assert!(!classify_is_web_service(
        22,
        "sshd",
        "/usr/sbin/sshd",
        false
    ));
    assert!(!classify_is_web_service(
        80,
        "System (Protected)",
        "System (Protected)",
        true
    ));
}

#[test]
fn detects_orphaned_mcp_processes_when_parent_pid_is_missing() {
    let input = RadarScanInput {
        scanned_at: 1_764_670_000,
        wsl_online: true,
        host_processes: vec![
            // Live IDE parent
            RawProcess {
                pid: 2000,
                ppid: 100,
                name: String::from("Code.exe"),
                command: String::from(
                    r"C:\Users\dev\AppData\Local\Programs\Microsoft VS Code\Code.exe",
                ),
                memory_mb: 450.0,
                is_protected: false,
                process_start_time: Some(10),
                source: RadarSource::Host,
            },
            // Active MCP child whose parent (2000) is alive
            RawProcess {
                pid: 2100,
                ppid: 2000,
                name: String::from("node.exe"),
                command: String::from("npx -y @modelcontextprotocol/server-filesystem C:\\src"),
                memory_mb: 84.2,
                is_protected: false,
                process_start_time: Some(20),
                source: RadarSource::Host,
            },
            // Orphaned MCP child whose parent (9999) has exited
            RawProcess {
                pid: 2200,
                ppid: 9999,
                name: String::from("node.exe"),
                command: String::from("node chrome-devtools-mcp --headless"),
                memory_mb: 164.5,
                is_protected: false,
                process_start_time: Some(30),
                source: RadarSource::Host,
            },
        ],
        wsl_processes: vec![
            // Orphaned WSL2 MCP reparented to init (PPID 1)
            RawProcess {
                pid: 550,
                ppid: 1,
                name: String::from("python3"),
                command: String::from("python3 -m fastmcp server.py"),
                memory_mb: 95.5,
                is_protected: false,
                process_start_time: None,
                source: RadarSource::Wsl2,
            },
        ],
        ..RadarScanInput::default()
    };

    let report = analyze(input);
    assert_eq!(report.mcp_processes.len(), 3);
    assert_eq!(report.orphan_count, 2);
    assert!((report.orphan_ram_mb - 260.0).abs() < 0.1);

    let active = report.mcp_processes.iter().find(|m| m.pid == 2100);
    assert!(active.is_some());
    if let Some(m) = active {
        assert!(!m.orphaned);
    }

    let host_orphan = report.mcp_processes.iter().find(|m| m.pid == 2200);
    assert!(host_orphan.is_some());
    if let Some(m) = host_orphan {
        assert!(m.orphaned);
    }

    let wsl_orphan = report.mcp_processes.iter().find(|m| m.pid == 550);
    assert!(wsl_orphan.is_some());
    if let Some(m) = wsl_orphan {
        assert!(m.orphaned);
    }
}

#[test]
fn handles_protected_system_pids_and_wsl_offline_gracefully() {
    let input = RadarScanInput {
        scanned_at: 1_764_670_000,
        wsl_online: false,
        host_sockets: vec![RawSocket {
            pid: 4,
            local_address: String::from("0.0.0.0"),
            local_port: 445,
            protocol: String::from("tcp"),
            source: RadarSource::Host,
        }],
        host_processes: vec![],
        docker_containers: vec![sample_docker_container(
            "ctr-web-1",
            "keel-nginx",
            "nginx:alpine",
            8080,
            80,
        )],
        ..RadarScanInput::default()
    };

    let report = analyze(input);
    assert!(!report.wsl_online);
    assert_eq!(report.ports.len(), 2);

    let sys_port = report.ports.iter().find(|p| p.pid == 4);
    assert!(sys_port.is_some());
    if let Some(sp) = sys_port {
        assert!(sp.is_protected);
        assert_eq!(sp.process_name, "System (Protected)");
        assert!(!sp.is_web_service);
    }

    let web_port = report.ports.iter().find(|p| p.local_port == 8080);
    assert!(web_port.is_some());
    if let Some(wp) = web_port {
        assert!(wp.is_web_service);
        assert_eq!(wp.source, RadarSource::Docker);
    }
}

#[test]
fn classifies_real_windows_ai_agents_and_mcp_servers() {
    let agy = classify_ai_mcp(
        "agy.exe",
        r#""C:\Users\dev\.antigravity\bin\agy.exe" --hub --session 123"#,
        false,
    )
    .expect("agy.exe should be detected");
    assert_eq!(agy.category, AiMcpCategory::AiAgent);
    assert_eq!(agy.display_label, "AI Agent: Antigravity (agy)");

    let claude = classify_ai_mcp(
        "claude.exe",
        r#""C:\Users\dev\.local\bin\claude.exe" --chrome-native-host"#,
        false,
    )
    .expect("claude.exe should be detected");
    assert_eq!(claude.category, AiMcpCategory::AiAgent);
    assert_eq!(claude.display_label, "AI Agent: Claude Code");

    let figcraft = classify_ai_mcp(
        "figcraft-cli.exe",
        r#""C:\Program Files\ArtCraft\FigCraft\figcraft-cli.exe" mcp"#,
        false,
    )
    .expect("figcraft-cli.exe mcp should be detected");
    assert_eq!(figcraft.category, AiMcpCategory::McpServer);
    assert_eq!(figcraft.display_label, "MCP Server: figcraft-cli");

    let chrome_mcp = classify_ai_mcp(
            "node.exe",
            r#""C:\Program Files\nodejs\node.exe" C:\Users\dev\AppData\Local\npm-cache\_npx\abc\node_modules\chrome-devtools-mcp\build\src\index.js --headless"#,
            false,
        )
        .expect("chrome-devtools-mcp should be detected");
    assert_eq!(chrome_mcp.category, AiMcpCategory::McpServer);
    assert_eq!(chrome_mcp.display_label, "MCP Server: chrome-devtools-mcp");

    let figma_mcp = classify_ai_mcp(
            "node.exe",
            r#""C:\Program Files\nodejs\node.exe" C:\Users\dev\AppData\Local\npm-cache\_npx\def\node_modules\figma-console-mcp\dist\index.js"#,
            false,
        )
        .expect("figma-console-mcp should be detected");
    assert_eq!(figma_mcp.category, AiMcpCategory::McpServer);
    assert_eq!(figma_mcp.display_label, "MCP Server: figma-console-mcp");

    let lang_srv = classify_ai_mcp(
            "language_server_windows_x64.exe",
            r#""C:\Users\dev\AppData\Local\Programs\Antigravity\resources\app\extensions\antigravity\bin\language_server_windows_x64.exe" --enable_lsp"#,
            false,
        )
        .expect("language_server_windows_x64.exe should be detected");
    assert_eq!(lang_srv.category, AiMcpCategory::AiRuntime);
    assert_eq!(
        lang_srv.display_label,
        "AI Runtime: Antigravity Language Server"
    );
}

#[test]
fn rejects_electron_subprocesses_and_unrelated_workspace_paths() {
    assert_eq!(
        classify_ai_mcp(
            "Antigravity IDE.exe",
            r#""C:\Program Files\Antigravity IDE\Antigravity IDE.exe" --type=renderer --user-data-dir=..."#,
            false
        ),
        None
    );
    assert_eq!(
        classify_ai_mcp(
            "windsurf.exe",
            r#""C:\Program Files\Windsurf\Windsurf.exe" --type=gpu-process"#,
            false
        ),
        None
    );
    assert_eq!(
        classify_ai_mcp(
            "chrome.exe",
            r#""C:\Program Files\Google\Chrome\Application\chrome.exe" --type=utility --utility-sub-type=network.mojom.NetworkService"#,
            false
        ),
        None
    );
    assert_eq!(
        classify_ai_mcp(
            "conhost.exe",
            r"\??\C:\WINDOWS\system32\conhost.exe 0x4",
            false
        ),
        None
    );
    // Vite running inside a directory named `ticket-23-dev-radar-ai-mcp` must NOT be misclassified as MCP
    assert_eq!(
        classify_ai_mcp(
            "node.exe",
            r"node.exe C:\Users\dev\orca\workspaces\Docker\ticket-23-dev-radar-ai-mcp\node_modules\vite\bin\vite.js --port 5173",
            false
        ),
        None
    );
}

#[test]
fn suppresses_cmd_wrapper_when_node_mcp_worker_is_present() {
    let input = RadarScanInput {
        scanned_at: 1_764_670_000,
        wsl_online: false,
        host_processes: vec![
            RawProcess {
                pid: 500,
                ppid: 100,
                name: String::from("agy.exe"),
                command: String::from(r"C:\Users\dev\.antigravity\bin\agy.exe --hub"),
                memory_mb: 110.0,
                is_protected: false,
                process_start_time: Some(10),
                source: RadarSource::Host,
            },
            RawProcess {
                pid: 510,
                ppid: 500,
                name: String::from("cmd.exe"),
                command: String::from("cmd.exe /d /s /c npx -y chrome-devtools-mcp"),
                memory_mb: 4.5,
                is_protected: false,
                process_start_time: Some(20),
                source: RadarSource::Host,
            },
            RawProcess {
                pid: 511,
                ppid: 510,
                name: String::from("node.exe"),
                command: String::from(
                    r"C:\Program Files\nodejs\node.exe C:\Users\dev\AppData\Local\npm-cache\_npx\123\node_modules\chrome-devtools-mcp\build\src\index.js",
                ),
                memory_mb: 98.2,
                is_protected: false,
                process_start_time: Some(21),
                source: RadarSource::Host,
            },
            RawProcess {
                pid: 512,
                ppid: 511,
                name: String::from("conhost.exe"),
                command: String::from(r"\??\C:\WINDOWS\system32\conhost.exe 0x4"),
                memory_mb: 6.0,
                is_protected: false,
                process_start_time: Some(22),
                source: RadarSource::Host,
            },
        ],
        ..RadarScanInput::default()
    };

    let report = analyze(input);
    let pids: Vec<u32> = report.mcp_processes.iter().map(|m| m.pid).collect();
    assert!(pids.contains(&500), "agy.exe should be kept");
    assert!(
        pids.contains(&511),
        "real node.exe MCP worker should be kept"
    );
    assert!(!pids.contains(&510), "cmd.exe wrapper should be suppressed");
    assert!(!pids.contains(&512), "conhost.exe should be ignored");
    assert_eq!(report.mcp_processes.len(), 2);
}

#[cfg(windows)]
#[test]
fn live_host_probe_integrates_with_analyzer_cleanly() {
    let probe = crate::radar::win_probe::probe_host();
    let report = analyze(RadarScanInput {
        scanned_at: 1_764_670_000,
        wsl_online: false,
        host_sockets: probe.sockets,
        host_processes: probe.processes,
        ..RadarScanInput::default()
    });

    // Verify no Electron helper processes or conhost.exe slipped into mcp_processes
    for m in &report.mcp_processes {
        let lower_cmd = m.command.to_ascii_lowercase();
        assert!(!lower_cmd.contains("--type=renderer"));
        assert!(!lower_cmd.contains("--type=gpu-process"));
        assert!(!lower_cmd.contains("--type=utility"));
        assert_ne!(m.name.to_ascii_lowercase(), "conhost.exe");
        assert_ne!(m.name.to_ascii_lowercase(), "powershell.exe");
    }
}

#[test]
fn suppresses_npx_cli_parent_when_child_worker_is_present() {
    let input = RadarScanInput {
        scanned_at: 1_764_670_000,
        wsl_online: false,
        host_processes: vec![
            RawProcess {
                pid: 700,
                ppid: 100,
                name: String::from("node.exe"),
                command: String::from(
                    r#""C:\Program Files\nodejs\node.exe" "C:\Program Files\nodejs\node_modules\npm\bin\npx-cli.js" -y chrome-devtools-mcp@latest"#,
                ),
                memory_mb: 55.0,
                is_protected: false,
                process_start_time: Some(10),
                source: RadarSource::Host,
            },
            RawProcess {
                pid: 701,
                ppid: 700,
                name: String::from("cmd.exe"),
                command: String::from(r"C:\WINDOWS\system32\cmd.exe /d /s /c chrome-devtools-mcp"),
                memory_mb: 4.0,
                is_protected: false,
                process_start_time: Some(11),
                source: RadarSource::Host,
            },
            RawProcess {
                pid: 702,
                ppid: 701,
                name: String::from("node.exe"),
                command: String::from(
                    r#""node" "C:\Users\dev\AppData\Local\npm-cache\_npx\abc\node_modules\chrome-devtools-mcp\build\src\index.js""#,
                ),
                memory_mb: 120.0,
                is_protected: false,
                process_start_time: Some(12),
                source: RadarSource::Host,
            },
        ],
        ..RadarScanInput::default()
    };

    let report = analyze(input);
    assert_eq!(report.mcp_processes.len(), 1);
    assert_eq!(report.mcp_processes[0].pid, 702);
}

#[test]
fn suppresses_wsl2_anonymous_and_docker_proxy_listeners_for_docker_published_ports() {
    let input = RadarScanInput {
        scanned_at: 1_764_670_000,
        wsl_online: true,
        host_sockets: vec![RawSocket {
            pid: 888,
            local_address: String::from("0.0.0.0"),
            local_port: 5433,
            protocol: String::from("tcp"),
            source: RadarSource::Host,
        }],
        host_processes: vec![RawProcess {
            pid: 888,
            ppid: 100,
            name: String::from("wslrelay.exe"),
            command: String::from(r"C:\WINDOWS\system32\wslrelay.exe"),
            memory_mb: 8.0,
            is_protected: false,
            process_start_time: Some(50),
            source: RadarSource::Host,
        }],
        wsl_sockets: vec![
            RawSocket {
                pid: 0,
                local_address: String::from("0.0.0.0"),
                local_port: 5433,
                protocol: String::from("tcp"),
                source: RadarSource::Wsl2,
            },
            RawSocket {
                pid: 400,
                local_address: String::from("0.0.0.0"),
                local_port: 5433,
                protocol: String::from("tcp"),
                source: RadarSource::Wsl2,
            },
        ],
        wsl_processes: vec![RawProcess {
            pid: 400,
            ppid: 1,
            name: String::from("docker-proxy"),
            command: String::from("/usr/bin/docker-proxy -proto tcp -host-port 5433"),
            memory_mb: 5.0,
            is_protected: false,
            process_start_time: None,
            source: RadarSource::Wsl2,
        }],
        docker_containers: vec![sample_docker_container(
            "ctr-neon-5433",
            "neon",
            "postgres:16-alpine",
            5433,
            5432,
        )],
    };

    let report = analyze(input);
    assert_eq!(report.ports.len(), 1);
    assert_eq!(report.ports[0].source, RadarSource::Docker);
    assert_eq!(report.ports[0].process_name, "neon");
    assert!(!report.ports[0].conflict);
    assert_eq!(report.conflict_count, 0);
}

#[test]
fn preserves_real_wsl2_app_conflict_with_docker_container() {
    let input = RadarScanInput {
        scanned_at: 1_764_670_000,
        wsl_online: true,
        wsl_sockets: vec![RawSocket {
            pid: 2400,
            local_address: String::from("127.0.0.1"),
            local_port: 3000,
            protocol: String::from("tcp"),
            source: RadarSource::Wsl2,
        }],
        wsl_processes: vec![RawProcess {
            pid: 2400,
            ppid: 10,
            name: String::from("node"),
            command: String::from("node server.js --port 3000"),
            memory_mb: 64.0,
            is_protected: false,
            process_start_time: None,
            source: RadarSource::Wsl2,
        }],
        docker_containers: vec![sample_docker_container(
            "ctr-web-3000",
            "web",
            "nginx:alpine",
            3000,
            80,
        )],
        ..RadarScanInput::default()
    };

    let report = analyze(input);
    assert_eq!(report.ports.len(), 2);
    assert!(report.ports.iter().all(|entry| entry.conflict));
    assert_eq!(report.conflict_count, 1);
}
