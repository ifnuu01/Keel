use super::*;
use crate::contracts::{
    ContainerDetail, ContainerState, ContainerSummary, EnvEntry, MountEntry, MountKind, PortBinding,
};
use bollard::errors::Error as BollardError;
use bollard::models::{MountPoint, MountPointTypeEnum};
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

#[test]
fn build_recreate_spec_preserves_named_volumes_and_networks() {
    let detail = ContainerDetail {
        summary: ContainerSummary {
            id: "old-1".to_string(),
            name: "pg-dev".to_string(),
            image: "postgres:16".to_string(),
            state: ContainerState::Running,
            status: "running".to_string(),
            compose_project: None,
            compose_service: None,
            ports: vec![PortBinding {
                host_ip: "127.0.0.1".to_string(),
                host_port: Some(5432),
                container_port: 5432,
                protocol: "tcp".to_string(),
            }],
            created_at: 0,
            cpu_pct: None,
            memory_mb: None,
            networks: vec!["backend".to_string(), "bridge".to_string()],
        },
        command: vec!["postgres".to_string()],
        restart_policy: "unless-stopped".to_string(),
        env: vec![EnvEntry {
            key: "POSTGRES_DB".to_string(),
            value: "app".to_string(),
            is_secret: false,
        }],
        mounts: vec![MountEntry {
            mount_type: MountKind::Volume,
            source: "pg_data".to_string(),
            destination: "/var/lib/postgresql/data".to_string(),
            read_only: false,
            is_windows_ntfs_path: false,
        }],
        labels: HashMap::new(),
    };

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

    let rebuilt = build_recreate_spec(&detail, None, None, &patch);
    assert!(rebuilt.is_ok());
    if let Ok(spec) = rebuilt {
        assert_eq!(spec.mounts.len(), 1);
        assert_eq!(spec.mounts[0].mount_type, MountKind::Volume);
        assert_eq!(spec.mounts[0].source, "pg_data");
        assert_eq!(spec.networks, vec!["backend", "bridge"]);
        assert_eq!(spec.ports[0].host_port, Some(5433));
        assert_eq!(spec.restart_policy.as_deref(), Some("always"));
    }
}
