use super::*;
use crate::contracts::{ContainerState, ContainerSummary, MountKind, PortBinding};
use bollard::errors::Error as BollardError;
use bollard::models::{
    ContainerInspectResponse, MountPoint, MountPointTypeEnum, RestartPolicyNameEnum,
};
use std::collections::HashMap;

#[test]
fn detects_windows_ntfs_bind_paths_accurately() {
    assert!(is_windows_ntfs_bind_path("/mnt/c/Users/dev/project"));
    assert!(is_windows_ntfs_bind_path("/mnt/D/repos/app"));
    assert!(is_windows_ntfs_bind_path("/mnt/e/"));
    assert!(is_windows_ntfs_bind_path("/mnt/c"));

    assert!(!is_windows_ntfs_bind_path("/mnt/wsl/docker-desktop"));
    assert!(!is_windows_ntfs_bind_path("/mnt/data/postgres"));
    assert!(!is_windows_ntfs_bind_path("/var/lib/docker/volumes/pg"));
    assert!(!is_windows_ntfs_bind_path("pg_named_volume"));
}

#[test]
fn classifies_secret_environment_keys() {
    assert!(is_secret_env_key("POSTGRES_PASSWORD"));
    assert!(is_secret_env_key("jwt_secret"));
    assert!(is_secret_env_key("GITHUB_TOKEN"));
    assert!(is_secret_env_key("OPENAI_API_KEY"));
    assert!(is_secret_env_key("my_key"));

    assert!(!is_secret_env_key("NODE_ENV"));
    assert!(!is_secret_env_key("POSTGRES_USER"));
    assert!(!is_secret_env_key("POSTGRES_DB"));
    assert!(!is_secret_env_key("PORT"));
}

#[test]
fn parse_env_entries_redacts_in_debug_and_marks_secrets() {
    let raw = vec![
        "POSTGRES_USER=postgres".to_string(),
        "POSTGRES_PASSWORD=super-secret-value".to_string(),
        "API_KEY=sk-123456".to_string(),
    ];
    let parsed = parse_env_entries(&raw);
    assert_eq!(parsed.len(), 3);
    assert!(!parsed[0].is_secret);
    assert!(parsed[1].is_secret);
    assert!(parsed[2].is_secret);

    let spec = CreateContainerSpec {
        name: Some("db".to_string()),
        image: "postgres:16".to_string(),
        cmd: None,
        entrypoint: None,
        working_dir: None,
        env: parsed,
        ports: Vec::new(),
        mounts: Vec::new(),
        restart_policy: None,
        labels: HashMap::new(),
        networks: Vec::new(),
    };
    let debug_output = format!("{spec:?}");
    assert!(!debug_output.contains("super-secret-value"));
    assert!(!debug_output.contains("sk-123456"));
    assert!(debug_output.contains("POSTGRES_PASSWORD=<redacted>"));
}

#[test]
fn parse_mount_entry_separates_volumes_and_flags_ntfs_binds() {
    let bind_mount = MountPoint {
        typ: Some(MountPointTypeEnum::BIND),
        name: None,
        source: Some("/mnt/c/Users/dev/app".to_string()),
        destination: Some("/workspace".to_string()),
        rw: Some(true),
        ..Default::default()
    };
    let volume_mount = MountPoint {
        typ: Some(MountPointTypeEnum::VOLUME),
        name: Some("pg_data_vol".to_string()),
        source: Some("/var/lib/docker/volumes/pg_data_vol/_data".to_string()),
        destination: Some("/var/lib/postgresql/data".to_string()),
        rw: Some(true),
        ..Default::default()
    };

    let parsed_bind = parse_mount_entry(&bind_mount);
    let parsed_vol = parse_mount_entry(&volume_mount);

    assert_eq!(parsed_bind.mount_type, MountKind::Bind);
    assert!(parsed_bind.is_windows_ntfs_path);

    assert_eq!(parsed_vol.mount_type, MountKind::Volume);
    assert_eq!(parsed_vol.source, "pg_data_vol");
    assert!(!parsed_vol.is_windows_ntfs_path);

    let (vols, others) = separate_named_volumes(&[parsed_bind, parsed_vol]);
    assert_eq!(vols.len(), 1);
    assert_eq!(vols[0].source, "pg_data_vol");
    assert_eq!(others.len(), 1);
    assert_eq!(others[0].mount_type, MountKind::Bind);
}

#[test]
fn groups_compose_stacks_and_counts_running_services() {
    let containers = vec![
        ContainerSummary {
            id: "1".to_string(),
            name: "web-1".to_string(),
            image: "nginx:latest".to_string(),
            state: ContainerState::Running,
            status: "Up 2m".to_string(),
            compose_project: Some("shop".to_string()),
            compose_service: Some("web".to_string()),
            ports: Vec::new(),
            created_at: 100,
            cpu_pct: None,
            memory_mb: None,
            networks: vec!["shop_default".to_string()],
        },
        ContainerSummary {
            id: "2".to_string(),
            name: "db-1".to_string(),
            image: "postgres:16".to_string(),
            state: ContainerState::Exited,
            status: "Exited (0)".to_string(),
            compose_project: Some("shop".to_string()),
            compose_service: Some("db".to_string()),
            ports: Vec::new(),
            created_at: 101,
            cpu_pct: None,
            memory_mb: None,
            networks: vec!["shop_default".to_string()],
        },
        ContainerSummary {
            id: "3".to_string(),
            name: "standalone".to_string(),
            image: "redis:7".to_string(),
            state: ContainerState::Running,
            status: "Up 1h".to_string(),
            compose_project: None,
            compose_service: None,
            ports: Vec::new(),
            created_at: 102,
            cpu_pct: None,
            memory_mb: None,
            networks: Vec::new(),
        },
    ];

    let mut dirs = HashMap::new();
    dirs.insert("shop".to_string(), "/home/dev/shop".to_string());

    let stacks = group_compose_stacks(&containers, &dirs);
    assert_eq!(stacks.len(), 1);
    assert_eq!(stacks[0].project, "shop");
    assert_eq!(stacks[0].total_services, 2);
    assert_eq!(stacks[0].running_services, 1);
    assert_eq!(stacks[0].working_dir.as_deref(), Some("/home/dev/shop"));
}

#[test]
fn rename_conflict_409_returns_user_readable_validation_error() {
    let bollard_err = BollardError::DockerResponseServerError {
        status_code: 409,
        message:
            "Conflict. The container name \"/pg-dev\" is already in use by container \"abc123\"."
                .to_string(),
    };
    let err = parse_rename_conflict("pg-dev", bollard_err);
    assert_eq!(err.code, "CONTAINER_NAME_CONFLICT");
    assert!(err.message.contains("pg-dev"));
}

fn inspect_fixture() -> ContainerInspectResponse {
    serde_json::from_value(serde_json::json!({
        "Id": "0123456789abcdef",
        "Name": "/pg-dev",
        "State": { "Status": "running" },
        "Config": {
            "Hostname": "0123456789ab",
            "User": "postgres",
            "Tty": true,
            "Image": "postgres:16",
            "Cmd": ["postgres"],
            "Env": ["POSTGRES_DB=app"],
            "ExposedPorts": { "5432/tcp": {}, "9000/tcp": {} },
            "Healthcheck": { "Test": ["CMD", "pg_isready"], "Interval": 5_000_000_000_i64 },
            "StopSignal": "SIGINT",
            "Labels": { "team": "core" }
        },
        "HostConfig": {
            "NetworkMode": "backend",
            "Memory": 268_435_456,
            "NanoCpus": 1_500_000_000,
            "CapAdd": ["SYS_NICE"],
            "Privileged": false,
            "ExtraHosts": ["host.docker.internal:host-gateway"],
            "Binds": ["pg_data:/var/lib/postgresql/data", "C:\\seed:/seed:ro"],
            "PortBindings": { "5432/tcp": [{ "HostIp": "127.0.0.1", "HostPort": "5432" }] },
            "RestartPolicy": { "Name": "unless-stopped" }
        },
        "Mounts": [
            { "Type": "volume", "Name": "pg_data", "Source": "/x", "Destination": "/var/lib/postgresql/data", "RW": true },
            { "Type": "volume", "Name": "anon123", "Source": "/y", "Destination": "/cache", "RW": true },
            { "Type": "bind", "Source": "C:\\seed", "Destination": "/seed", "RW": false }
        ],
        "NetworkSettings": { "Networks": {
            "backend": {
                "Aliases": ["0123456789ab", "db"],
                "IPAMConfig": { "IPv4Address": "172.30.0.9" },
                "NetworkID": "net-1", "EndpointID": "ep-1", "Gateway": "172.30.0.1",
                "IPAddress": "172.30.0.9", "MacAddress": "02:42:ac:1e:00:09"
            },
            "bridge": { "Aliases": null, "NetworkID": "net-0", "IPAddress": "172.17.0.2" }
        } }
    }))
    .expect("inspect fixture")
}

#[test]
fn recreate_plan_changes_only_the_patched_fields() {
    let patch = ContainerEditSpec {
        ports: Some(vec![PortBinding {
            host_ip: "127.0.0.1".to_string(),
            host_port: Some(5433),
            container_port: 5432,
            protocol: "tcp".to_string(),
        }]),
        restart_policy: Some("always".to_string()),
        ..Default::default()
    };
    let raw = inspect_fixture();
    let plan = build_recreate_plan(&raw, &patch).expect("plan");
    let config = plan.config;
    let host = config.host_config.expect("host config");

    // Patched
    let bindings = host.port_bindings.expect("bindings");
    let pg = bindings["5432/tcp"].as_ref().expect("pg binding");
    assert_eq!(pg[0].host_port.as_deref(), Some("5433"));
    assert_eq!(
        host.restart_policy.and_then(|p| p.name),
        Some(RestartPolicyNameEnum::ALWAYS)
    );

    // Untouched
    let old = raw.host_config.expect("old host config");
    assert_eq!(host.memory, old.memory);
    assert_eq!(host.nano_cpus, old.nano_cpus);
    assert_eq!(host.cap_add, old.cap_add);
    assert_eq!(host.extra_hosts, old.extra_hosts);
    assert_eq!(host.binds, old.binds);
    assert_eq!(config.user.as_deref(), Some("postgres"));
    assert_eq!(config.tty, Some(true));
    assert_eq!(config.stop_signal.as_deref(), Some("SIGINT"));
    assert!(config.healthcheck.is_some());
    assert_eq!(config.env, Some(vec!["POSTGRES_DB=app".to_string()]));
    let exposed = config.exposed_ports.expect("exposed");
    assert!(exposed.contains_key("9000/tcp") && exposed.contains_key("5432/tcp"));
    assert_eq!(
        config.hostname, None,
        "generated hostname must not be copied"
    );
}

#[test]
fn recreate_plan_keeps_anonymous_volumes_and_network_identity() {
    let plan =
        build_recreate_plan(&inspect_fixture(), &ContainerEditSpec::default()).expect("plan");
    let host = plan.config.host_config.expect("host config");

    let mounts = host.mounts.expect("anonymous volume mount");
    assert_eq!(mounts.len(), 1, "listed binds must not be mounted twice");
    assert_eq!(mounts[0].source.as_deref(), Some("anon123"));
    assert_eq!(mounts[0].target.as_deref(), Some("/cache"));

    let endpoints = plan
        .config
        .networking_config
        .expect("primary network")
        .endpoints_config;
    let backend = &endpoints["backend"];
    assert_eq!(backend.aliases, Some(vec!["db".to_string()]));
    assert_eq!(
        backend
            .ipam_config
            .as_ref()
            .and_then(|ipam| ipam.ipv4_address.as_deref()),
        Some("172.30.0.9")
    );
    assert_eq!(backend.endpoint_id, None);
    assert_eq!(backend.mac_address, None);
    assert_eq!(plan.secondary_networks.len(), 1);
    assert_eq!(plan.secondary_networks[0].0, "bridge");
    assert_eq!(plan.networks, vec!["backend", "bridge"]);
}

#[test]
fn recreate_plan_leaves_shared_network_namespaces_alone() {
    for mode in ["host", "none", "container:abc"] {
        let mut raw = inspect_fixture();
        if let Some(host) = raw.host_config.as_mut() {
            host.network_mode = Some(mode.to_string());
        }
        let plan = build_recreate_plan(&raw, &ContainerEditSpec::default()).expect("plan");
        assert!(plan.config.networking_config.is_none(), "{mode}");
        assert!(plan.secondary_networks.is_empty(), "{mode}");
    }
}
