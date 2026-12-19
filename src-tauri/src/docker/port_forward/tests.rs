use super::*;
use std::io::ErrorKind;
use std::net::Ipv4Addr;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;
use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};
use tokio::net::{TcpListener, TcpStream};

struct FixedProbe(DirectProbeOutcome);

impl PortReachabilityProbe for FixedProbe {
    fn probe_loopback_tcp<'a>(
        &'a self,
        _port: u16,
    ) -> Pin<Box<dyn Future<Output = DirectProbeOutcome> + Send + 'a>> {
        let outcome = self.0;
        Box::pin(async move { outcome })
    }
}

struct EchoRelayFactory {
    bind_count: Arc<AtomicUsize>,
}

impl EchoRelayFactory {
    fn new() -> Self {
        Self {
            bind_count: Arc::new(AtomicUsize::new(0)),
        }
    }
}

impl PortRelayFactory for EchoRelayFactory {
    fn bind_forwarder<'a>(
        &'a self,
        _distro: &'a str,
        binding: &'a PublishedTcpPort,
    ) -> Pin<Box<dyn Future<Output = BindForwardOutcome> + Send + 'a>> {
        let bind_count = Arc::clone(&self.bind_count);
        Box::pin(async move {
            let listener = match TcpListener::bind((Ipv4Addr::LOCALHOST, binding.host_port)).await {
                Ok(l) => l,
                Err(err)
                    if matches!(
                        err.kind(),
                        ErrorKind::AddrInUse | ErrorKind::PermissionDenied
                    ) =>
                {
                    return BindForwardOutcome::SkippedPortInUse;
                }
                Err(err) => return BindForwardOutcome::Failed(err.to_string()),
            };
            bind_count.fetch_add(1, Ordering::AcqRel);
            let cancel = CancellationToken::new();
            let loop_cancel = cancel.clone();
            let accept_task = tokio::spawn(async move {
                loop {
                    tokio::select! {
                        () = loop_cancel.cancelled() => break,
                        res = listener.accept() => {
                            let Ok((mut stream, _)) = res else {
                                break;
                            };
                            tokio::spawn(async move {
                                let mut buf = [0u8; 64];
                                if let Ok(n) = stream.read(&mut buf).await {
                                    if n > 0 {
                                        let _ = stream.write_all(&buf[..n]).await;
                                    }
                                }
                            });
                        }
                    }
                }
            });
            BindForwardOutcome::Bound(ActivePortForwardHandle {
                container_id: binding.container_id.clone(),
                host_port: binding.host_port,
                container_port: binding.container_port,
                container_pid: binding.container_pid,
                cancel,
                accept_task,
                mtls_relay: None,
            })
        })
    }
}

async fn reserve_free_port() -> u16 {
    let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0))
        .await
        .expect("bind ephemeral port");
    listener.local_addr().expect("local addr").port()
}

#[test]
fn extract_forwardable_tcp_ports_filters_udp_zero_and_non_loopback_ips() {
    let ports = vec![
        PortBinding {
            host_ip: String::from("0.0.0.0"),
            host_port: Some(55457),
            container_port: 5432,
            protocol: String::from("tcp"),
        },
        PortBinding {
            host_ip: String::from("127.0.0.1"),
            host_port: Some(55457),
            container_port: 5432,
            protocol: String::from("tcp"),
        },
        PortBinding {
            host_ip: String::from("0.0.0.0"),
            host_port: Some(5353),
            container_port: 5353,
            protocol: String::from("udp"),
        },
        PortBinding {
            host_ip: String::from("0.0.0.0"),
            host_port: None,
            container_port: 80,
            protocol: String::from("tcp"),
        },
        PortBinding {
            host_ip: String::from("10.0.0.5"),
            host_port: Some(8080),
            container_port: 80,
            protocol: String::from("tcp"),
        },
    ];

    let extracted = extract_forwardable_tcp_ports("ctr-1", &ports, Some(4242));
    assert_eq!(
        extracted,
        vec![PublishedTcpPort {
            container_id: String::from("ctr-1"),
            host_port: 55457,
            container_port: 5432,
            container_pid: Some(4242),
        }]
    );
}

#[test]
fn classify_docker_event_maps_start_stop_die_destroy_cleanly() {
    let mk = |entity_type: &str, action: &str| DockerDeltaEvent {
        entity_type: entity_type.to_string(),
        action: action.to_string(),
        entity_id: String::from("abc"),
        timestamp: 0,
    };

    assert_eq!(
        classify_docker_event(&mk("container", "start")),
        PortForwardAction::ReconcileContainer(String::from("abc"))
    );
    assert_eq!(
        classify_docker_event(&mk("container", "stop")),
        PortForwardAction::TeardownContainer(String::from("abc"))
    );
    assert_eq!(
        classify_docker_event(&mk("container", "die")),
        PortForwardAction::TeardownContainer(String::from("abc"))
    );
    assert_eq!(
        classify_docker_event(&mk("container", "destroy")),
        PortForwardAction::TeardownContainer(String::from("abc"))
    );
    assert_eq!(
        classify_docker_event(&mk("image", "pull")),
        PortForwardAction::Ignore
    );
}

#[test]
fn build_wsl_port_relay_exec_args_uses_exec_without_shell() {
    assert_eq!(
        build_wsl_port_relay_exec_args(
            "keel-wsl",
            ForwardTarget::WslHostLoopback { host_port: 55457 }
        ),
        vec![
            "-d",
            "keel-wsl",
            "-u",
            "root",
            "--exec",
            "socat",
            "STDIO",
            "TCP:127.0.0.1:55457"
        ]
    );
    assert_eq!(
        build_wsl_port_relay_exec_args(
            "keel-wsl",
            ForwardTarget::ContainerNetns {
                pid: 99,
                container_port: 5432
            }
        ),
        vec![
            "-d",
            "keel-wsl",
            "-u",
            "root",
            "--exec",
            "nsenter",
            "-t",
            "99",
            "-n",
            "socat",
            "STDIO",
            "TCP:127.0.0.1:5432"
        ]
    );
}

#[tokio::test]
async fn direct_probe_skips_when_localhost_port_is_already_reachable() {
    let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0))
        .await
        .expect("bind direct listener");
    let port = listener.local_addr().expect("local addr").port();

    let factory = EchoRelayFactory::new();
    let bind_count = Arc::clone(&factory.bind_count);
    let registry = PortForwardRegistry::new(SystemPortReachabilityProbe, factory);

    let desired = vec![PublishedTcpPort {
        container_id: String::from("ctr-nat"),
        host_port: port,
        container_port: 80,
        container_pid: Some(123),
    }];
    registry
        .reconcile_container_ports("keel-wsl", "ctr-nat", &desired)
        .await;

    assert_eq!(registry.active_ports(), [] as [u16; 0]);
    assert_eq!(bind_count.load(Ordering::Acquire), 0);
    drop(listener);
}

#[tokio::test]
async fn port_conflict_addr_in_use_skips_gracefully_without_affecting_other_ports() {
    let conflict_listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0))
        .await
        .expect("occupy conflicting port");
    let conflict_port = conflict_listener
        .local_addr()
        .expect("conflict addr")
        .port();
    let free_port = reserve_free_port().await;

    let registry = PortForwardRegistry::new(
        FixedProbe(DirectProbeOutcome::Unreachable),
        EchoRelayFactory::new(),
    );
    let desired = vec![
        PublishedTcpPort {
            container_id: String::from("ctr-conflict"),
            host_port: conflict_port,
            container_port: 80,
            container_pid: Some(10),
        },
        PublishedTcpPort {
            container_id: String::from("ctr-conflict"),
            host_port: free_port,
            container_port: 81,
            container_pid: Some(10),
        },
    ];
    registry
        .reconcile_container_ports("keel-wsl", "ctr-conflict", &desired)
        .await;

    assert_eq!(registry.active_ports(), vec![free_port]);
    registry.teardown_all().await;
    drop(conflict_listener);
}

#[tokio::test]
async fn forwarder_proxies_tcp_traffic_and_releases_socket_on_container_stop() {
    let port = reserve_free_port().await;
    let registry = PortForwardRegistry::new(
        FixedProbe(DirectProbeOutcome::Unreachable),
        EchoRelayFactory::new(),
    );
    let desired = vec![PublishedTcpPort {
        container_id: String::from("ctr-echo"),
        host_port: port,
        container_port: 5432,
        container_pid: Some(555),
    }];
    registry
        .reconcile_container_ports("keel-wsl", "ctr-echo", &desired)
        .await;
    assert_eq!(registry.active_ports(), vec![port]);

    let mut client = TcpStream::connect((Ipv4Addr::LOCALHOST, port))
        .await
        .expect("connect forwarded port");
    client.write_all(b"ping").await.expect("write ping");
    let mut buf = [0u8; 4];
    client.read_exact(&mut buf).await.expect("read echo");
    assert_eq!(&buf, b"ping");
    drop(client);

    registry.teardown_container("ctr-echo").await;
    assert_eq!(registry.active_ports(), [] as [u16; 0]);

    // Socket must be released immediately after stop/die teardown.
    let rebound = TcpListener::bind((Ipv4Addr::LOCALHOST, port))
        .await
        .expect("rebind port immediately after teardown");
    drop(rebound);
}

#[tokio::test]
async fn container_recreate_on_same_port_stops_old_listener_before_binding_new() {
    let port = reserve_free_port().await;
    let factory = EchoRelayFactory::new();
    let bind_count = Arc::clone(&factory.bind_count);
    let registry = PortForwardRegistry::new(FixedProbe(DirectProbeOutcome::Unreachable), factory);

    let first = vec![PublishedTcpPort {
        container_id: String::from("ctr-old"),
        host_port: port,
        container_port: 5432,
        container_pid: Some(100),
    }];
    registry
        .reconcile_container_ports("keel-wsl", "ctr-old", &first)
        .await;
    assert_eq!(bind_count.load(Ordering::Acquire), 1);

    // Same container + same PID is idempotent (no duplicate bind).
    registry
        .reconcile_container_ports("keel-wsl", "ctr-old", &first)
        .await;
    assert_eq!(bind_count.load(Ordering::Acquire), 1);

    // Recreated container claiming the same host port stops old listener first, then binds cleanly.
    let replacement = vec![PublishedTcpPort {
        container_id: String::from("ctr-new"),
        host_port: port,
        container_port: 5432,
        container_pid: Some(200),
    }];
    registry
        .reconcile_container_ports("keel-wsl", "ctr-new", &replacement)
        .await;
    assert_eq!(bind_count.load(Ordering::Acquire), 2);
    assert_eq!(registry.active_ports(), vec![port]);

    registry.teardown_all().await;
}

#[tokio::test]
async fn stop_all_tears_down_all_forwarders_for_sleep_and_stop_engine() {
    let p1 = reserve_free_port().await;
    let p2 = reserve_free_port().await;
    let registry = PortForwardRegistry::new(
        FixedProbe(DirectProbeOutcome::Unreachable),
        EchoRelayFactory::new(),
    );

    registry
        .reconcile_container_ports(
            "keel-wsl",
            "ctr-1",
            &[PublishedTcpPort {
                container_id: String::from("ctr-1"),
                host_port: p1,
                container_port: 80,
                container_pid: Some(1),
            }],
        )
        .await;
    registry
        .reconcile_container_ports(
            "keel-wsl",
            "ctr-2",
            &[PublishedTcpPort {
                container_id: String::from("ctr-2"),
                host_port: p2,
                container_port: 5432,
                container_pid: Some(2),
            }],
        )
        .await;
    assert_eq!(registry.active_ports().len(), 2);

    registry.teardown_all().await;
    assert_eq!(registry.active_ports(), [] as [u16; 0]);

    let l1 = TcpListener::bind((Ipv4Addr::LOCALHOST, p1))
        .await
        .expect("p1 released");
    let l2 = TcpListener::bind((Ipv4Addr::LOCALHOST, p2))
        .await
        .expect("p2 released");
    drop((l1, l2));
}

#[test]
fn extract_ports_from_inspect_prefers_network_settings_for_dynamic_ports() {
    use bollard::models::{
        ContainerInspectResponse, HostConfig, NetworkSettings, PortBinding as BollardPortBinding,
    };
    use std::collections::HashMap;

    let mut host_bindings = HashMap::new();
    host_bindings.insert(
        String::from("80/tcp"),
        Some(vec![BollardPortBinding {
            host_ip: Some(String::from("0.0.0.0")),
            host_port: Some(String::new()),
        }]),
    );

    let mut runtime_ports = HashMap::new();
    runtime_ports.insert(
        String::from("80/tcp"),
        Some(vec![BollardPortBinding {
            host_ip: Some(String::from("0.0.0.0")),
            host_port: Some(String::from("32768")),
        }]),
    );

    let dynamic_inspect = ContainerInspectResponse {
        host_config: Some(HostConfig {
            port_bindings: Some(host_bindings),
            ..Default::default()
        }),
        network_settings: Some(NetworkSettings {
            ports: Some(runtime_ports),
            ..Default::default()
        }),
        ..Default::default()
    };

    let extracted = watcher::extract_ports_from_inspect(&dynamic_inspect);
    assert_eq!(
        extracted,
        vec![PortBinding {
            host_ip: String::from("0.0.0.0"),
            host_port: Some(32768),
            container_port: 80,
            protocol: String::from("tcp"),
        }]
    );

    let mut fallback_bindings = HashMap::new();
    fallback_bindings.insert(
        String::from("5432/tcp"),
        Some(vec![BollardPortBinding {
            host_ip: Some(String::from("127.0.0.1")),
            host_port: Some(String::from("55457")),
        }]),
    );
    let fallback_inspect = ContainerInspectResponse {
        host_config: Some(HostConfig {
            port_bindings: Some(fallback_bindings),
            ..Default::default()
        }),
        network_settings: None,
        ..Default::default()
    };

    let fallback = watcher::extract_ports_from_inspect(&fallback_inspect);
    assert_eq!(
        fallback,
        vec![PortBinding {
            host_ip: String::from("127.0.0.1"),
            host_port: Some(55457),
            container_port: 5432,
            protocol: String::from("tcp"),
        }]
    );
}
