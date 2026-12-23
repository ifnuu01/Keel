use super::{
    ContainerEditSpec, CreateContainerSpec, RecreateResult, COMPOSE_PROJECT_LABEL,
    COMPOSE_SERVICE_LABEL, SECRET_ENV_KEYWORDS,
};
use crate::contracts::{
    ContainerDetail, ContainerState, ContainerSummary, EnvEntry, KeelError, KeelResult, MountEntry,
    MountKind, PortBinding,
};
use crate::docker::client::{map_bollard_error, DockerClient};
use bollard::container::{
    Config, CreateContainerOptions, InspectContainerOptions, ListContainersOptions,
    NetworkingConfig, RemoveContainerOptions, RenameContainerOptions, RestartContainerOptions,
    StartContainerOptions, StopContainerOptions,
};
use bollard::errors::Error as BollardError;
use bollard::models::{
    ContainerInspectResponse, ContainerSummary as BollardContainerSummary, EndpointSettings,
    HostConfig, Mount, MountPoint, MountPointTypeEnum, MountTypeEnum,
    PortBinding as BollardPortBinding, RestartPolicy, RestartPolicyNameEnum,
};
use bollard::network::ConnectNetworkOptions;
use std::collections::HashMap;
use std::future::Future;
use std::pin::Pin;
use tracing::{info, warn};
use uuid::Uuid;

// ============================================================================
// Pure Domain Normalization & Classification Helpers
// ============================================================================

/// Returns `true` if a bind mount source path points into Windows NTFS via WSL2 (`/mnt/[a-zA-Z]/`).
pub fn is_windows_ntfs_bind_path(source: &str) -> bool {
    let trimmed = source.trim();
    let Some(rest) = trimmed.strip_prefix("/mnt/") else {
        return false;
    };
    let mut chars = rest.chars();
    let Some(drive) = chars.next() else {
        return false;
    };
    if !drive.is_ascii_alphabetic() {
        return false;
    }
    match chars.next() {
        Some('/') | None => true,
        Some(_) => false,
    }
}

/// Classifies whether an environment variable key likely holds a secret.
/// Matches `PASSWORD`, `SECRET`, `TOKEN`, or `KEY` case-insensitively.
pub fn is_secret_env_key(key: &str) -> bool {
    let upper = key.to_ascii_uppercase();
    SECRET_ENV_KEYWORDS
        .iter()
        .any(|needle| upper.contains(needle))
}

/// Parses Docker `KEY=VALUE` environment strings into [`EnvEntry`] with secret flags.
pub fn parse_env_entries(raw_env: &[String]) -> Vec<EnvEntry> {
    raw_env
        .iter()
        .map(|entry| match entry.split_once('=') {
            Some((k, v)) => EnvEntry {
                key: k.to_string(),
                value: v.to_string(),
                is_secret: is_secret_env_key(k),
            },
            None => EnvEntry {
                key: entry.clone(),
                value: String::new(),
                is_secret: is_secret_env_key(entry),
            },
        })
        .collect()
}

/// Normalizes a Docker container state string into [`ContainerState`].
pub fn parse_container_state(raw: Option<&str>) -> ContainerState {
    match raw.map(str::to_ascii_lowercase).as_deref() {
        Some("running") => ContainerState::Running,
        Some("paused") => ContainerState::Paused,
        Some("restarting") => ContainerState::Restarting,
        Some("exited") => ContainerState::Exited,
        Some("created") => ContainerState::Created,
        Some("dead") => ContainerState::Dead,
        _ => ContainerState::Unknown,
    }
}

/// Normalizes a bollard [`MountPoint`] into Keel's [`MountEntry`], flagging `/mnt/[a-zA-Z]/`
/// bind mounts and distinguishing `Volume` mounts from `Bind` and `Tmpfs`.
pub fn parse_mount_entry(mount: &MountPoint) -> MountEntry {
    let mount_type = match mount.typ {
        Some(MountPointTypeEnum::VOLUME) => MountKind::Volume,
        Some(MountPointTypeEnum::TMPFS) => MountKind::Tmpfs,
        _ => MountKind::Bind,
    };

    let source = match mount_type {
        MountKind::Volume => mount
            .name
            .clone()
            .filter(|n| !n.trim().is_empty())
            .or_else(|| mount.source.clone())
            .unwrap_or_default(),
        MountKind::Bind | MountKind::Tmpfs => mount.source.clone().unwrap_or_default(),
    };

    let destination = mount.destination.clone().unwrap_or_default();
    let read_only = !mount.rw.unwrap_or(true);
    let is_windows_ntfs_path = mount_type == MountKind::Bind && is_windows_ntfs_bind_path(&source);

    MountEntry {
        mount_type,
        source,
        destination,
        read_only,
        is_windows_ntfs_path,
    }
}

/// Splits mounts into `(named_volumes, other_mounts)` so Named Volumes can be handled
/// independently from host bind mounts and tmpfs mounts.
pub fn separate_named_volumes(mounts: &[MountEntry]) -> (Vec<MountEntry>, Vec<MountEntry>) {
    let mut volumes = Vec::new();
    let mut others = Vec::new();
    for entry in mounts {
        if entry.mount_type == MountKind::Volume {
            volumes.push(entry.clone());
        } else {
            others.push(entry.clone());
        }
    }
    (volumes, others)
}

/// Parses a Docker rename error, turning HTTP `409 Conflict` into a clear validation error.
pub fn parse_rename_conflict(new_name: &str, err: BollardError) -> KeelError {
    match &err {
        BollardError::DockerResponseServerError {
            status_code: 409,
            message,
        } => KeelError::with_detail(
            "CONTAINER_NAME_CONFLICT",
            format!("Container name '{new_name}' is already in use. Choose a unique name."),
            message.clone(),
        ),
        other => {
            let text = other.to_string();
            let lower = text.to_ascii_lowercase();
            if lower.contains("already in use") && lower.contains("conflict") {
                KeelError::with_detail(
                    "CONTAINER_NAME_CONFLICT",
                    format!("Container name '{new_name}' is already in use. Choose a unique name."),
                    text,
                )
            } else {
                map_bollard_error("rename_container", err)
            }
        }
    }
}

/// Parses a restart policy string (`"no"`, `"always"`, `"unless-stopped"`, `"on-failure"`, `"on-failure:5"`).
pub fn parse_restart_policy(raw: &str) -> KeelResult<RestartPolicy> {
    let trimmed = raw.trim();
    if trimmed.is_empty() || trimmed.eq_ignore_ascii_case("no") {
        return Ok(RestartPolicy {
            name: Some(RestartPolicyNameEnum::NO),
            maximum_retry_count: None,
        });
    }
    if trimmed.eq_ignore_ascii_case("always") {
        return Ok(RestartPolicy {
            name: Some(RestartPolicyNameEnum::ALWAYS),
            maximum_retry_count: None,
        });
    }
    if trimmed.eq_ignore_ascii_case("unless-stopped") {
        return Ok(RestartPolicy {
            name: Some(RestartPolicyNameEnum::UNLESS_STOPPED),
            maximum_retry_count: None,
        });
    }
    if trimmed.eq_ignore_ascii_case("on-failure") {
        return Ok(RestartPolicy {
            name: Some(RestartPolicyNameEnum::ON_FAILURE),
            maximum_retry_count: None,
        });
    }
    if let Some(count_str) = trimmed
        .strip_prefix("on-failure:")
        .or_else(|| trimmed.strip_prefix("ON-FAILURE:"))
    {
        let count = count_str.parse::<i64>().map_err(|_| {
            KeelError::with_detail(
                "INVALID_RESTART_POLICY",
                format!("Invalid restart policy retry count in '{trimmed}'"),
                "Expected a non-negative integer after 'on-failure:'",
            )
        })?;
        if count < 0 {
            return Err(KeelError::with_detail(
                "INVALID_RESTART_POLICY",
                format!("Restart policy retry count cannot be negative: '{trimmed}'"),
                "Expected a non-negative integer after 'on-failure:'",
            ));
        }
        return Ok(RestartPolicy {
            name: Some(RestartPolicyNameEnum::ON_FAILURE),
            maximum_retry_count: Some(count),
        });
    }

    Err(KeelError::with_detail(
        "INVALID_RESTART_POLICY",
        format!("Unsupported restart policy '{trimmed}'"),
        "Supported values: no, always, unless-stopped, on-failure, on-failure:<count>",
    ))
}

pub(super) fn format_restart_policy(policy: Option<&RestartPolicy>) -> String {
    let Some(policy) = policy else {
        return "no".to_string();
    };
    match policy.name {
        Some(RestartPolicyNameEnum::ALWAYS) => "always".to_string(),
        Some(RestartPolicyNameEnum::UNLESS_STOPPED) => "unless-stopped".to_string(),
        Some(RestartPolicyNameEnum::ON_FAILURE) => match policy.maximum_retry_count {
            Some(n) if n > 0 => format!("on-failure:{n}"),
            _ => "on-failure".to_string(),
        },
        _ => "no".to_string(),
    }
}

pub(super) fn strip_leading_slash(name: &str) -> String {
    name.trim_start_matches('/').to_string()
}

pub(super) fn normalize_container_summary(raw: BollardContainerSummary) -> ContainerSummary {
    let id = raw.id.unwrap_or_default();
    let name = raw
        .names
        .as_ref()
        .and_then(|names| names.first())
        .map_or_else(|| id.chars().take(12).collect(), |n| strip_leading_slash(n));
    let image = raw.image.unwrap_or_else(|| "<none>".to_string());
    let state = parse_container_state(raw.state.as_deref());
    let status = raw.status.unwrap_or_default();

    let labels = raw.labels.unwrap_or_default();
    let compose_project = labels.get(COMPOSE_PROJECT_LABEL).cloned();
    let compose_service = labels.get(COMPOSE_SERVICE_LABEL).cloned();

    let ports = raw
        .ports
        .unwrap_or_default()
        .into_iter()
        .map(|p| PortBinding {
            host_ip: p.ip.unwrap_or_else(|| "0.0.0.0".to_string()),
            host_port: p.public_port,
            container_port: p.private_port,
            protocol: p
                .typ
                .map_or_else(|| "tcp".to_string(), |t| t.to_string().to_ascii_lowercase()),
        })
        .collect();

    let mut networks: Vec<String> = raw
        .network_settings
        .and_then(|ns| ns.networks)
        .map_or_default(|map| map.into_keys().collect());
    networks.sort();

    ContainerSummary {
        id,
        name,
        image,
        state,
        status,
        compose_project,
        compose_service,
        ports,
        created_at: raw.created.unwrap_or(0),
        cpu_pct: None,
        memory_mb: None,
        networks,
    }
}

pub(super) fn extract_ports_from_inspect(inspect: &ContainerInspectResponse) -> Vec<PortBinding> {
    let mut bindings = Vec::new();
    let port_map = inspect
        .host_config
        .as_ref()
        .and_then(|hc| hc.port_bindings.as_ref());

    if let Some(map) = port_map {
        for (container_spec, host_entries) in map {
            let (port_str, proto) = match container_spec.split_once('/') {
                Some((p, pr)) => (p, pr.to_ascii_lowercase()),
                None => (container_spec.as_str(), "tcp".to_string()),
            };
            let Ok(container_port) = port_str.parse::<u16>() else {
                continue;
            };

            match host_entries {
                Some(entries) if !entries.is_empty() => {
                    for entry in entries {
                        let host_ip = entry
                            .host_ip
                            .clone()
                            .filter(|s| !s.is_empty())
                            .unwrap_or_else(|| "0.0.0.0".to_string());
                        let host_port = entry
                            .host_port
                            .as_deref()
                            .and_then(|p| p.parse::<u16>().ok());
                        bindings.push(PortBinding {
                            host_ip,
                            host_port,
                            container_port,
                            protocol: proto.clone(),
                        });
                    }
                }
                _ => {
                    bindings.push(PortBinding {
                        host_ip: "0.0.0.0".to_string(),
                        host_port: None,
                        container_port,
                        protocol: proto,
                    });
                }
            }
        }
    }

    bindings.sort_by(|a, b| {
        (a.container_port, a.host_port, &a.protocol).cmp(&(
            b.container_port,
            b.host_port,
            &b.protocol,
        ))
    });
    bindings
}

pub(super) fn normalize_container_detail(inspect: &ContainerInspectResponse) -> ContainerDetail {
    let id = inspect.id.clone().unwrap_or_default();
    let name = inspect
        .name
        .as_deref()
        .map_or_else(|| id.chars().take(12).collect(), strip_leading_slash);

    let cfg = inspect.config.as_ref();
    let image = cfg
        .and_then(|c| c.image.clone())
        .or_else(|| inspect.image.clone())
        .unwrap_or_else(|| "<none>".to_string());

    let state_str = inspect
        .state
        .as_ref()
        .and_then(|s| s.status.as_ref())
        .map(std::string::ToString::to_string);
    let state = parse_container_state(state_str.as_deref());
    let status = state_str.unwrap_or_else(|| "unknown".to_string());

    let labels = cfg.and_then(|c| c.labels.clone()).unwrap_or_default();
    let compose_project = labels.get(COMPOSE_PROJECT_LABEL).cloned();
    let compose_service = labels.get(COMPOSE_SERVICE_LABEL).cloned();

    let ports = extract_ports_from_inspect(inspect);

    let mut networks: Vec<String> = inspect
        .network_settings
        .as_ref()
        .and_then(|ns| ns.networks.as_ref())
        .map_or_default(|map| map.keys().cloned().collect());
    networks.sort();

    let command = cfg.and_then(|c| c.cmd.clone()).unwrap_or_default();
    let restart_policy = format_restart_policy(
        inspect
            .host_config
            .as_ref()
            .and_then(|hc| hc.restart_policy.as_ref()),
    );
    let env = cfg
        .and_then(|c| c.env.as_deref())
        .map_or_default(parse_env_entries);

    let mounts = inspect
        .mounts
        .as_deref()
        .unwrap_or(&[])
        .iter()
        .map(parse_mount_entry)
        .collect();

    let summary = ContainerSummary {
        id,
        name,
        image,
        state,
        status,
        compose_project,
        compose_service,
        ports,
        created_at: 0,
        cpu_pct: None,
        memory_mb: None,
        networks,
    };

    ContainerDetail {
        summary,
        command,
        restart_policy,
        env,
        mounts,
        labels,
    }
}

pub(super) fn validate_ports(ports: &[PortBinding]) -> KeelResult<()> {
    for port in ports {
        if port.container_port == 0 {
            return Err(KeelError::new("INVALID_PORT", "Container port cannot be 0"));
        }
        let proto = port.protocol.to_ascii_lowercase();
        if proto != "tcp" && proto != "udp" && proto != "sctp" {
            return Err(KeelError::with_detail(
                "INVALID_PORT_PROTOCOL",
                format!("Unsupported port protocol '{}'", port.protocol),
                "Supported protocols: tcp, udp, sctp",
            ));
        }
    }
    Ok(())
}

#[allow(
    clippy::zero_sized_map_values,
    reason = "bollard Config::exposed_ports API requires HashMap<String, HashMap<(), ()>>"
)]
type ExposedPorts = HashMap<String, HashMap<(), ()>>;
type PortBindings = HashMap<String, Option<Vec<BollardPortBinding>>>;

fn build_port_maps(ports: &[PortBinding]) -> (ExposedPorts, PortBindings) {
    let mut exposed_ports = ExposedPorts::new();
    let mut port_bindings = PortBindings::new();

    for port in ports {
        let proto = if port.protocol.trim().is_empty() {
            "tcp".to_string()
        } else {
            port.protocol.to_ascii_lowercase()
        };
        let key = format!("{}/{}", port.container_port, proto);
        exposed_ports.entry(key.clone()).or_default();

        let binding = BollardPortBinding {
            host_ip: if port.host_ip.trim().is_empty() {
                None
            } else {
                Some(port.host_ip.clone())
            },
            host_port: port.host_port.map(|p| p.to_string()),
        };

        port_bindings
            .entry(key)
            .or_insert_with(|| Some(Vec::new()))
            .get_or_insert_with(Vec::new)
            .push(binding);
    }

    (exposed_ports, port_bindings)
}

pub(super) fn build_bollard_config(spec: &CreateContainerSpec) -> KeelResult<Config<String>> {
    validate_ports(&spec.ports)?;

    let restart_policy = match spec.restart_policy.as_deref() {
        Some(raw) => Some(parse_restart_policy(raw)?),
        None => None,
    };

    let (exposed_ports, port_bindings) = build_port_maps(&spec.ports);

    let mounts: Vec<Mount> = spec
        .mounts
        .iter()
        .map(|m| Mount {
            target: Some(m.destination.clone()),
            source: if m.source.is_empty() {
                None
            } else {
                Some(m.source.clone())
            },
            typ: Some(match m.mount_type {
                MountKind::Bind => MountTypeEnum::BIND,
                MountKind::Volume => MountTypeEnum::VOLUME,
                MountKind::Tmpfs => MountTypeEnum::TMPFS,
            }),
            read_only: Some(m.read_only),
            ..Default::default()
        })
        .collect();

    let env: Vec<String> = spec
        .env
        .iter()
        .map(|e| format!("{}={}", e.key, e.value))
        .collect();

    let host_config = HostConfig {
        port_bindings: if port_bindings.is_empty() {
            None
        } else {
            Some(port_bindings)
        },
        mounts: if mounts.is_empty() {
            None
        } else {
            Some(mounts)
        },
        restart_policy,
        ..Default::default()
    };

    let networking_config = spec.networks.first().map(|primary| {
        let mut endpoints_config = HashMap::new();
        endpoints_config.insert(primary.clone(), EndpointSettings::default());
        NetworkingConfig { endpoints_config }
    });

    Ok(Config {
        image: Some(spec.image.clone()),
        cmd: spec.cmd.clone(),
        entrypoint: spec.entrypoint.clone(),
        working_dir: spec.working_dir.clone(),
        env: if env.is_empty() { None } else { Some(env) },
        exposed_ports: if exposed_ports.is_empty() {
            None
        } else {
            Some(exposed_ports)
        },
        labels: if spec.labels.is_empty() {
            None
        } else {
            Some(spec.labels.clone())
        },
        host_config: Some(host_config),
        networking_config,
        ..Default::default()
    })
}

/// Everything needed to create the replacement of an existing container.
pub(super) struct RecreatePlan {
    pub(super) name: String,
    pub(super) config: Config<String>,
    /// Networks joined after creation; the primary one travels in `config`.
    pub(super) secondary_networks: Vec<(String, EndpointSettings)>,
    pub(super) preserved_volumes: Vec<String>,
    pub(super) networks: Vec<String>,
}

/// Builds the replacement from the container's own raw configuration and changes only what the
/// patch names, so limits, healthcheck, devices, capabilities, user, network aliases, anonymous
/// volumes and any option Keel has no field for survive an edit.
pub(super) fn build_recreate_plan(
    raw: &ContainerInspectResponse,
    patch: &ContainerEditSpec,
) -> KeelResult<RecreatePlan> {
    let detail = normalize_container_detail(raw);
    let short_id: String = detail.summary.id.chars().take(12).collect();
    let mut host_config = raw.host_config.clone().unwrap_or_default();
    if host_config.auto_remove == Some(true) {
        return Err(KeelError::new(
            "RECREATE_AUTO_REMOVE",
            "This container was started with --rm: Docker deletes it as soon as it stops, so there would be no backup to roll back to. Create a new container instead.",
        ));
    }
    let mut config = raw.config.clone().map_or_default(Config::from);

    let named = |value: &Option<String>| value.clone().filter(|v| !v.trim().is_empty());
    let name = named(&patch.name).unwrap_or_else(|| detail.summary.name.clone());
    config.image = Some(named(&patch.image).unwrap_or_else(|| detail.summary.image.clone()));
    if let Some(cmd) = &patch.cmd {
        config.cmd = Some(cmd.clone());
    }
    if let Some(env) = &patch.env {
        config.env = Some(
            env.iter()
                .map(|entry| format!("{}={}", entry.key, entry.value))
                .collect(),
        );
    }
    if let Some(policy) = &patch.restart_policy {
        host_config.restart_policy = Some(parse_restart_policy(policy)?);
    }
    if let Some(ports) = &patch.ports {
        validate_ports(ports)?;
        if !same_ports(ports, &detail.summary.ports) {
            replace_published_ports(&mut config, &mut host_config, ports);
        }
    }

    // Docker fills the hostname with the container's own id; a copy would name a dead container.
    if config.hostname.as_deref() == Some(short_id.as_str()) {
        config.hostname = None;
    }
    keep_unlisted_volumes(raw, &mut host_config);

    let mode = host_config.network_mode.clone().unwrap_or_default();
    let shares_other_namespace = mode.starts_with("container:");
    if shares_other_namespace {
        config.hostname = None;
        config.domainname = None;
        config.exposed_ports = None;
        host_config.port_bindings = None;
    }
    let mut secondary_networks = Vec::new();
    if mode != "host" && mode != "none" && !shares_other_namespace {
        let primary = match mode.as_str() {
            "" | "default" => "bridge",
            other => other,
        };
        let mut attached: Vec<(String, EndpointSettings)> = raw
            .network_settings
            .as_ref()
            .and_then(|settings| settings.networks.clone())
            .unwrap_or_default()
            .into_iter()
            .map(|(network, endpoint)| {
                let reusable = reusable_endpoint(&network, endpoint, &short_id);
                (network, reusable)
            })
            .collect();
        attached.sort_by(|a, b| a.0.cmp(&b.0));
        // `NetworkMode` may hold the network's id instead of its name.
        let primary_idx = attached
            .iter()
            .position(|(network, _)| network == primary)
            .or_else(|| {
                let networks = raw.network_settings.as_ref()?.networks.as_ref()?;
                attached.iter().position(|(network, _)| {
                    networks
                        .get(network)
                        .and_then(|endpoint| endpoint.network_id.as_deref())
                        == Some(primary)
                })
            });
        if let Some(idx) = primary_idx {
            let (network, endpoint) = attached.remove(idx);
            host_config.network_mode = Some(network.clone());
            config.networking_config = Some(NetworkingConfig {
                endpoints_config: HashMap::from([(network, endpoint)]),
            });
        }
        secondary_networks = attached;
    }
    config.host_config = Some(host_config);

    let (volumes, _) = separate_named_volumes(&detail.mounts);
    Ok(RecreatePlan {
        name,
        config,
        secondary_networks,
        preserved_volumes: volumes.into_iter().map(|volume| volume.source).collect(),
        networks: detail.summary.networks,
    })
}

fn same_ports(a: &[PortBinding], b: &[PortBinding]) -> bool {
    a.len() == b.len() && a.iter().all(|port| b.contains(port))
}

fn replace_published_ports(
    config: &mut Config<String>,
    host_config: &mut HostConfig,
    ports: &[PortBinding],
) {
    let (exposed, bindings) = build_port_maps(ports);
    let still_exposed = config.exposed_ports.get_or_insert_default();
    // A port that was only exposed because it was published goes away with its binding.
    if let Some(previous) = &host_config.port_bindings {
        still_exposed.retain(|port, _| !previous.contains_key(port));
    }
    still_exposed.extend(exposed);
    host_config.port_bindings = Some(bindings);
}

/// Re-attaches volumes that only exist at runtime, such as the anonymous volume behind an image's
/// `VOLUME` instruction. Without this the replacement would start with a new, empty one.
fn keep_unlisted_volumes(raw: &ContainerInspectResponse, host_config: &mut HostConfig) {
    let bind_targets: Vec<String> = host_config
        .binds
        .iter()
        .flatten()
        .filter_map(|bind| bind_destination(bind))
        .collect();
    for point in raw.mounts.iter().flatten() {
        let (Some(MountPointTypeEnum::VOLUME), Some(volume), Some(target)) =
            (point.typ, &point.name, &point.destination)
        else {
            continue;
        };
        let listed = bind_targets.iter().any(|bound| bound == target);
        let declared = host_config
            .mounts
            .iter_mut()
            .flatten()
            .find(|mount| mount.target.as_deref() == Some(target.as_str()));
        if let Some(mount) = declared {
            // `--mount type=volume,target=/x` without a source is anonymous as well.
            if mount.source.as_deref().is_none_or(str::is_empty) {
                mount.source = Some(volume.clone());
            }
            continue;
        }
        if listed {
            continue;
        }
        host_config.mounts.get_or_insert_default().push(Mount {
            target: Some(target.clone()),
            source: Some(volume.clone()),
            typ: Some(MountTypeEnum::VOLUME),
            read_only: Some(point.rw == Some(false)),
            ..Default::default()
        });
    }
}

/// Container path of a `source:/target[:options]` bind; the source may be a `C:\...` path.
fn bind_destination(bind: &str) -> Option<String> {
    let start = bind.find(":/")? + 1;
    let target = bind.get(start..)?;
    Some(target.split(':').next().unwrap_or(target).to_string())
}

/// Keeps what the user configured on a network attachment and drops what Docker assigned.
fn reusable_endpoint(
    network: &str,
    endpoint: EndpointSettings,
    short_id: &str,
) -> EndpointSettings {
    // The default bridge rejects aliases and static addresses.
    let is_default_bridge = network == "bridge";
    let aliases = endpoint
        .aliases
        .filter(|_| !is_default_bridge)
        .map(|aliases| {
            aliases
                .into_iter()
                .filter(|alias| alias != short_id)
                .collect::<Vec<String>>()
        })
        .filter(|aliases| !aliases.is_empty());
    EndpointSettings {
        aliases,
        ipam_config: endpoint.ipam_config.filter(|_| !is_default_bridge),
        links: endpoint.links,
        driver_opts: endpoint.driver_opts,
        ..Default::default()
    }
}

// ============================================================================
// Docker Engine Operations
// ============================================================================

pub async fn list_containers(
    client: &DockerClient,
    all: bool,
) -> KeelResult<Vec<ContainerSummary>> {
    let options = ListContainersOptions::<String> {
        all,
        ..Default::default()
    };

    let raw = client
        .docker()
        .list_containers(Some(options))
        .await
        .map_err(|err| map_bollard_error("list_containers", err))?;

    let mut summaries: Vec<ContainerSummary> =
        raw.into_iter().map(normalize_container_summary).collect();
    summaries.sort_by(|a, b| a.name.cmp(&b.name));
    Ok(summaries)
}

pub async fn inspect_container(
    client: &DockerClient,
    id_or_name: &str,
) -> KeelResult<ContainerDetail> {
    let raw = client
        .docker()
        .inspect_container(id_or_name, Some(InspectContainerOptions { size: false }))
        .await
        .map_err(|err| map_bollard_error("inspect_container", err))?;

    Ok(normalize_container_detail(&raw))
}

pub async fn create_container(
    client: &DockerClient,
    spec: &CreateContainerSpec,
) -> KeelResult<String> {
    let config = build_bollard_config(spec)?;
    let options = spec.name.as_ref().map(|name| CreateContainerOptions {
        name: name.as_str(),
        platform: None,
    });

    let response = client
        .docker()
        .create_container(options, config)
        .await
        .map_err(|err| map_bollard_error("create_container", err))?;

    // Connect any additional networks beyond the primary network configured at creation time.
    for network in spec.networks.iter().skip(1) {
        let connect_opts = ConnectNetworkOptions {
            container: response.id.as_str(),
            endpoint_config: EndpointSettings::default(),
        };
        if let Err(err) = client.docker().connect_network(network, connect_opts).await {
            warn!(
                container_id = %response.id,
                network = %network,
                "Failed to attach secondary network to container"
            );
            let _ = remove_container(client, &response.id, true, false).await;
            return Err(map_bollard_error("connect_network", err));
        }
    }

    info!(container_id = %response.id, image = %spec.image, "Created container");
    Ok(response.id)
}

async fn create_from_plan(client: &DockerClient, plan: &RecreatePlan) -> KeelResult<String> {
    let options = CreateContainerOptions {
        name: plan.name.as_str(),
        platform: None,
    };
    let response = client
        .docker()
        .create_container(Some(options), plan.config.clone())
        .await
        .map_err(|err| map_bollard_error("create_container", err))?;

    for (network, endpoint) in &plan.secondary_networks {
        let connect_opts = ConnectNetworkOptions {
            container: response.id.clone(),
            endpoint_config: endpoint.clone(),
        };
        if let Err(err) = client.docker().connect_network(network, connect_opts).await {
            let _ = remove_container(client, &response.id, true, false).await;
            return Err(map_bollard_error("connect_network", err));
        }
    }
    info!(container_id = %response.id, "Created replacement container");
    Ok(response.id)
}

pub async fn start_container(client: &DockerClient, id: &str) -> KeelResult<()> {
    client
        .docker()
        .start_container(id, None::<StartContainerOptions<String>>)
        .await
        .map_err(|err| map_bollard_error("start_container", err))
}

pub async fn stop_container(
    client: &DockerClient,
    id: &str,
    timeout_secs: Option<i64>,
) -> KeelResult<()> {
    let opts = timeout_secs.map(|t| StopContainerOptions { t });
    client
        .docker()
        .stop_container(id, opts)
        .await
        .map_err(|err| map_bollard_error("stop_container", err))
}

pub async fn restart_container(
    client: &DockerClient,
    id: &str,
    timeout_secs: Option<i64>,
) -> KeelResult<()> {
    let opts = timeout_secs.map(|t| RestartContainerOptions {
        t: t.clamp(0, isize::MAX as i64) as isize,
    });
    client
        .docker()
        .restart_container(id, opts)
        .await
        .map_err(|err| map_bollard_error("restart_container", err))
}

pub async fn pause_container(client: &DockerClient, id: &str) -> KeelResult<()> {
    client
        .docker()
        .pause_container(id)
        .await
        .map_err(|err| map_bollard_error("pause_container", err))
}

pub async fn unpause_container(client: &DockerClient, id: &str) -> KeelResult<()> {
    client
        .docker()
        .unpause_container(id)
        .await
        .map_err(|err| map_bollard_error("unpause_container", err))
}

pub async fn rename_container(client: &DockerClient, id: &str, new_name: &str) -> KeelResult<()> {
    let trimmed = new_name.trim();
    if trimmed.is_empty() {
        return Err(KeelError::new(
            "INVALID_CONTAINER_NAME",
            "New container name cannot be empty",
        ));
    }

    let opts = RenameContainerOptions { name: trimmed };
    client
        .docker()
        .rename_container(id, opts)
        .await
        .map_err(|err| parse_rename_conflict(trimmed, err))
}

pub async fn remove_container(
    client: &DockerClient,
    id: &str,
    force: bool,
    remove_volumes: bool,
) -> KeelResult<()> {
    let opts = RemoveContainerOptions {
        force,
        v: remove_volumes,
        link: false,
    };
    client
        .docker()
        .remove_container(id, Some(opts))
        .await
        .map_err(|err| map_bollard_error("remove_container", err))
}

type BoxFuture<'a, T> = Pin<Box<dyn Future<Output = T> + Send + 'a>>;

trait RecreateOps {
    fn inspect_raw<'a>(
        &'a self,
        id: &'a str,
    ) -> BoxFuture<'a, KeelResult<ContainerInspectResponse>>;
    fn unpause<'a>(&'a self, id: &'a str) -> BoxFuture<'a, KeelResult<()>>;
    fn stop<'a>(&'a self, id: &'a str, timeout_secs: Option<i64>) -> BoxFuture<'a, KeelResult<()>>;
    fn rename<'a>(&'a self, id: &'a str, new_name: &'a str) -> BoxFuture<'a, KeelResult<()>>;
    fn create<'a>(&'a self, plan: &'a RecreatePlan) -> BoxFuture<'a, KeelResult<String>>;
    fn start<'a>(&'a self, id: &'a str) -> BoxFuture<'a, KeelResult<()>>;
    fn remove<'a>(
        &'a self,
        id: &'a str,
        force: bool,
        remove_volumes: bool,
    ) -> BoxFuture<'a, KeelResult<()>>;
}

struct DockerRecreateOps<'a> {
    client: &'a DockerClient,
}

impl RecreateOps for DockerRecreateOps<'_> {
    fn inspect_raw<'a>(
        &'a self,
        id: &'a str,
    ) -> BoxFuture<'a, KeelResult<ContainerInspectResponse>> {
        Box::pin(async move {
            self.client
                .docker()
                .inspect_container(id, Some(InspectContainerOptions { size: false }))
                .await
                .map_err(|err| map_bollard_error("edit_recreate:inspect", err))
        })
    }

    fn unpause<'a>(&'a self, id: &'a str) -> BoxFuture<'a, KeelResult<()>> {
        Box::pin(unpause_container(self.client, id))
    }

    fn stop<'a>(&'a self, id: &'a str, timeout_secs: Option<i64>) -> BoxFuture<'a, KeelResult<()>> {
        Box::pin(stop_container(self.client, id, timeout_secs))
    }

    fn rename<'a>(&'a self, id: &'a str, new_name: &'a str) -> BoxFuture<'a, KeelResult<()>> {
        Box::pin(rename_container(self.client, id, new_name))
    }

    fn create<'a>(&'a self, plan: &'a RecreatePlan) -> BoxFuture<'a, KeelResult<String>> {
        Box::pin(create_from_plan(self.client, plan))
    }

    fn start<'a>(&'a self, id: &'a str) -> BoxFuture<'a, KeelResult<()>> {
        Box::pin(start_container(self.client, id))
    }

    fn remove<'a>(
        &'a self,
        id: &'a str,
        force: bool,
        remove_volumes: bool,
    ) -> BoxFuture<'a, KeelResult<()>> {
        Box::pin(remove_container(self.client, id, force, remove_volumes))
    }
}

async fn rollback_backup<O: RecreateOps>(
    ops: &O,
    old_id: &str,
    old_name: &str,
    was_running: bool,
) -> String {
    if let Err(rename_err) = ops.rename(old_id, old_name).await {
        warn!(
            container_id = %old_id,
            original_name = %old_name,
            error = %rename_err,
            "Failed to restore original container name during recreate rollback"
        );
        return format!(
            "Rollback rename to '{old_name}' failed: {rename_err} (backup container '{old_id}' is still preserved)."
        );
    }
    if was_running {
        if let Err(start_err) = ops.start(old_id).await {
            warn!(
                container_id = %old_id,
                original_name = %old_name,
                error = %start_err,
                "Failed to restart original container during recreate rollback"
            );
            return format!(
                "Restored original container name '{old_name}', but restarting it failed: {start_err}."
            );
        }
        return format!("Rolled back: restored '{old_name}' and restarted it.");
    }
    format!("Rolled back: restored '{old_name}' (kept stopped as before).")
}

/// Inspects an existing container's Named Volumes and Networks, stops and renames the old
/// container to a temporary backup name WITHOUT removing it or its volumes, creates and starts
/// a replacement with updated `ports`/`env`/`restart_policy`, re-attaches Named Volumes and
/// Networks, and deletes the backup container only after create + start succeed.
/// On create or start failure, rolls back the backup rename (and restarts if originally running).
pub async fn edit_recreate(
    client: &DockerClient,
    id: &str,
    patch: &ContainerEditSpec,
) -> KeelResult<RecreateResult> {
    let ops = DockerRecreateOps { client };
    edit_recreate_with_ops(&ops, id, patch).await
}

async fn edit_recreate_with_ops<O: RecreateOps>(
    ops: &O,
    id: &str,
    patch: &ContainerEditSpec,
) -> KeelResult<RecreateResult> {
    // 1. Inspect existing container before any destructive step.
    let raw = ops.inspect_raw(id).await?;

    let detail = normalize_container_detail(&raw);
    let old_id = detail.summary.id.clone();
    let old_name = detail.summary.name.clone();
    let was_running = matches!(
        detail.summary.state,
        ContainerState::Running | ContainerState::Paused | ContainerState::Restarting
    );

    // 2. Build and validate the replacement BEFORE stopping/renaming the existing container.
    let plan = build_recreate_plan(&raw, patch)?;
    let preserved_volumes = plan.preserved_volumes.clone();
    let volume_summary = if preserved_volumes.is_empty() {
        "none".to_string()
    } else {
        preserved_volumes.join(", ")
    };

    // 3. Stop old container if running, paused, or restarting.
    if detail.summary.state == ContainerState::Paused {
        ops.unpause(&old_id).await?;
    }
    if was_running {
        ops.stop(&old_id, Some(10)).await?;
    }

    // 4. Rename existing container to a temporary backup name instead of deleting it prematurely.
    let short_uuid: String = Uuid::new_v4()
        .simple()
        .to_string()
        .chars()
        .take(8)
        .collect();
    let backup_name = format!("{old_name}-keel-backup-{short_uuid}");
    if let Err(err) = ops.rename(&old_id, &backup_name).await {
        let restart_note = if was_running {
            match ops.start(&old_id).await {
                Ok(()) => " Original container was restarted.",
                Err(restart_err) => {
                    warn!(
                        container_id = %old_id,
                        error = %restart_err,
                        "Failed to restart original container after backup rename failure"
                    );
                    " Failed to restart original container."
                }
            }
        } else {
            ""
        };
        return Err(KeelError::with_detail(
            "RECREATE_BACKUP_RENAME_FAILED",
            format!(
                "Failed to rename existing container '{old_name}' to backup '{backup_name}' before recreate."
            ),
            format!("Cause: {err}.{restart_note} Named Volumes ({volume_summary}) remain intact."),
        ));
    }

    // 5. Create replacement container with preserved Named Volumes & Networks.
    let new_name = plan.name.clone();
    let new_id = match ops.create(&plan).await {
        Ok(created_id) => created_id,
        Err(err) => {
            let rollback_note = rollback_backup(ops, &old_id, &old_name, was_running).await;
            return Err(KeelError::with_detail(
                "RECREATE_FAILED",
                format!(
                    "Failed to create replacement container '{new_name}'. Named Volumes were preserved."
                ),
                format!(
                    "Cause: {err}. {rollback_note} Named Volumes ({volume_summary}) remain intact."
                ),
            ));
        }
    };

    // 6. Start replacement container safely; roll back on startup failure.
    if let Err(err) = ops.start(&new_id).await {
        let cleanup_note = match ops.remove(&new_id, true, false).await {
            Ok(()) => String::new(),
            Err(rm_err) => {
                warn!(
                    container_id = %new_id,
                    error = %rm_err,
                    "Failed to remove unstarted replacement container during recreate rollback"
                );
                format!(" Failed to remove unstarted replacement '{new_id}': {rm_err}.")
            }
        };
        let rollback_note = rollback_backup(ops, &old_id, &old_name, was_running).await;
        return Err(KeelError::with_detail(
            "RECREATE_START_FAILED",
            format!(
                "Replacement container '{new_name}' ({new_id}) failed to start and was rolled back. Named Volumes remain intact."
            ),
            format!(
                "Cause: {err}.{cleanup_note} {rollback_note} Named Volumes ({volume_summary}) remain intact."
            ),
        ));
    }

    // 7. Delete backup container only after replacement created and started cleanly.
    if let Err(err) = ops.remove(&old_id, false, false).await {
        warn!(
            backup_container_id = %old_id,
            backup_name = %backup_name,
            error = %err,
            "Replacement container started successfully, but removing backup container failed"
        );
    }

    Ok(RecreateResult {
        old_container_id: old_id,
        new_container_id: new_id,
        name: new_name,
        preserved_volumes,
        reattached_networks: plan.networks,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use bollard::models::{
        ContainerConfig, ContainerState as BollardContainerState, ContainerStateStatusEnum,
    };
    use std::sync::Mutex;

    #[derive(Debug, Clone, PartialEq, Eq)]
    enum OpCall {
        Inspect(String),
        Unpause(String),
        Stop(String),
        Rename(String, String),
        Create(String),
        Start(String),
        Remove(String, bool, bool),
    }

    struct MockRecreateOps {
        raw: ContainerInspectResponse,
        calls: Mutex<Vec<OpCall>>,
        fail_create: bool,
        fail_start_new: bool,
        fail_rename_to_backup: bool,
    }

    impl MockRecreateOps {
        fn new(name: &str, status: ContainerStateStatusEnum) -> Self {
            Self {
                raw: ContainerInspectResponse {
                    id: Some("old-container-id".to_string()),
                    name: Some(format!("/{name}")),
                    image: Some("nginx:1.25".to_string()),
                    state: Some(BollardContainerState {
                        status: Some(status),
                        ..Default::default()
                    }),
                    config: Some(ContainerConfig {
                        image: Some("nginx:1.25".to_string()),
                        ..Default::default()
                    }),
                    ..Default::default()
                },
                calls: Mutex::new(Vec::new()),
                fail_create: false,
                fail_start_new: false,
                fail_rename_to_backup: false,
            }
        }

        fn recorded_calls(&self) -> Vec<OpCall> {
            self.calls.lock().map_or_else(|_| Vec::new(), |g| g.clone())
        }
    }

    impl RecreateOps for MockRecreateOps {
        fn inspect_raw<'a>(
            &'a self,
            id: &'a str,
        ) -> BoxFuture<'a, KeelResult<ContainerInspectResponse>> {
            Box::pin(async move {
                self.calls
                    .lock()
                    .expect("calls lock")
                    .push(OpCall::Inspect(id.to_string()));
                Ok(self.raw.clone())
            })
        }

        fn unpause<'a>(&'a self, id: &'a str) -> BoxFuture<'a, KeelResult<()>> {
            Box::pin(async move {
                self.calls
                    .lock()
                    .expect("calls lock")
                    .push(OpCall::Unpause(id.to_string()));
                Ok(())
            })
        }

        fn stop<'a>(
            &'a self,
            id: &'a str,
            _timeout_secs: Option<i64>,
        ) -> BoxFuture<'a, KeelResult<()>> {
            Box::pin(async move {
                self.calls
                    .lock()
                    .expect("calls lock")
                    .push(OpCall::Stop(id.to_string()));
                Ok(())
            })
        }

        fn rename<'a>(&'a self, id: &'a str, new_name: &'a str) -> BoxFuture<'a, KeelResult<()>> {
            Box::pin(async move {
                self.calls
                    .lock()
                    .expect("calls lock")
                    .push(OpCall::Rename(id.to_string(), new_name.to_string()));
                if self.fail_rename_to_backup && new_name.contains("-keel-backup-") {
                    return Err(KeelError::new("RENAME_FAILED", "mock rename error"));
                }
                Ok(())
            })
        }

        fn create<'a>(&'a self, plan: &'a RecreatePlan) -> BoxFuture<'a, KeelResult<String>> {
            Box::pin(async move {
                self.calls
                    .lock()
                    .expect("calls lock")
                    .push(OpCall::Create(plan.name.clone()));
                if self.fail_create {
                    return Err(KeelError::new("CREATE_FAILED", "mock create failure"));
                }
                Ok("new-container-id".to_string())
            })
        }

        fn start<'a>(&'a self, id: &'a str) -> BoxFuture<'a, KeelResult<()>> {
            Box::pin(async move {
                self.calls
                    .lock()
                    .expect("calls lock")
                    .push(OpCall::Start(id.to_string()));
                if self.fail_start_new && id == "new-container-id" {
                    return Err(KeelError::new("START_FAILED", "port already in use"));
                }
                Ok(())
            })
        }

        fn remove<'a>(
            &'a self,
            id: &'a str,
            force: bool,
            remove_volumes: bool,
        ) -> BoxFuture<'a, KeelResult<()>> {
            Box::pin(async move {
                self.calls.lock().expect("calls lock").push(OpCall::Remove(
                    id.to_string(),
                    force,
                    remove_volumes,
                ));
                Ok(())
            })
        }
    }

    #[tokio::test]
    async fn recreate_renames_to_backup_creates_starts_and_deletes_backup_on_success() {
        let ops = MockRecreateOps::new("web-app", ContainerStateStatusEnum::RUNNING);
        let result =
            edit_recreate_with_ops(&ops, "old-container-id", &ContainerEditSpec::default())
                .await
                .expect("recreate should succeed");

        assert_eq!(result.old_container_id, "old-container-id");
        assert_eq!(result.new_container_id, "new-container-id");
        assert_eq!(result.name, "web-app");

        let calls = ops.recorded_calls();
        assert_eq!(calls.len(), 6);
        assert_eq!(calls[0], OpCall::Inspect("old-container-id".to_string()));
        assert_eq!(calls[1], OpCall::Stop("old-container-id".to_string()));
        match &calls[2] {
            OpCall::Rename(id, backup) => {
                assert_eq!(id, "old-container-id");
                assert!(
                    backup.starts_with("web-app-keel-backup-"),
                    "unexpected backup name: {backup}"
                );
            }
            other => panic!("expected backup rename, got {other:?}"),
        }
        assert_eq!(calls[3], OpCall::Create("web-app".to_string()));
        assert_eq!(calls[4], OpCall::Start("new-container-id".to_string()));
        assert_eq!(
            calls[5],
            OpCall::Remove("old-container-id".to_string(), false, false)
        );
    }

    #[tokio::test]
    async fn recreate_rolls_back_rename_and_restarts_running_container_when_create_fails() {
        let mut ops = MockRecreateOps::new("api-srv", ContainerStateStatusEnum::RUNNING);
        ops.fail_create = true;

        let err = edit_recreate_with_ops(&ops, "old-container-id", &ContainerEditSpec::default())
            .await
            .expect_err("create failure must propagate");
        assert_eq!(err.code, "RECREATE_FAILED");

        let calls = ops.recorded_calls();
        assert!(
            !calls
                .iter()
                .any(|c| matches!(c, OpCall::Remove(id, _, _) if id == "old-container-id")),
            "backup container must NOT be deleted when create fails"
        );
        // After failed Create, must rename back to original name and restart original container.
        let create_pos = calls
            .iter()
            .position(|c| matches!(c, OpCall::Create(_)))
            .expect("create called");
        assert_eq!(
            calls[create_pos + 1],
            OpCall::Rename("old-container-id".to_string(), "api-srv".to_string())
        );
        assert_eq!(
            calls[create_pos + 2],
            OpCall::Start("old-container-id".to_string())
        );
    }

    #[tokio::test]
    async fn recreate_rolls_back_rename_without_restarting_when_originally_stopped() {
        let mut ops = MockRecreateOps::new("worker", ContainerStateStatusEnum::EXITED);
        ops.fail_create = true;

        let err = edit_recreate_with_ops(&ops, "old-container-id", &ContainerEditSpec::default())
            .await
            .expect_err("create failure must propagate");
        assert_eq!(err.code, "RECREATE_FAILED");

        let calls = ops.recorded_calls();
        assert!(
            !calls.iter().any(|c| matches!(c, OpCall::Start(_))),
            "stopped container must NOT be started on rollback"
        );
        assert_eq!(
            calls.last(),
            Some(&OpCall::Rename(
                "old-container-id".to_string(),
                "worker".to_string()
            ))
        );
    }

    #[tokio::test]
    async fn recreate_removes_unstarted_replacement_and_restores_backup_when_start_fails() {
        let mut ops = MockRecreateOps::new("db", ContainerStateStatusEnum::RUNNING);
        ops.fail_start_new = true;

        let err = edit_recreate_with_ops(&ops, "old-container-id", &ContainerEditSpec::default())
            .await
            .expect_err("start failure must propagate");
        assert_eq!(err.code, "RECREATE_START_FAILED");

        let calls = ops.recorded_calls();
        assert!(
            !calls
                .iter()
                .any(|c| matches!(c, OpCall::Remove(id, _, _) if id == "old-container-id")),
            "backup container must NOT be deleted when replacement start fails"
        );
        let start_new_pos = calls
            .iter()
            .position(|c| c == &OpCall::Start("new-container-id".to_string()))
            .expect("start new called");
        assert_eq!(
            calls[start_new_pos + 1],
            OpCall::Remove("new-container-id".to_string(), true, false)
        );
        assert_eq!(
            calls[start_new_pos + 2],
            OpCall::Rename("old-container-id".to_string(), "db".to_string())
        );
        assert_eq!(
            calls[start_new_pos + 3],
            OpCall::Start("old-container-id".to_string())
        );
    }

    #[tokio::test]
    async fn recreate_restarts_running_container_if_backup_rename_fails() {
        let mut ops = MockRecreateOps::new("cache", ContainerStateStatusEnum::RUNNING);
        ops.fail_rename_to_backup = true;

        let err = edit_recreate_with_ops(&ops, "old-container-id", &ContainerEditSpec::default())
            .await
            .expect_err("rename failure must propagate");
        assert_eq!(err.code, "RECREATE_BACKUP_RENAME_FAILED");

        let calls = ops.recorded_calls();
        assert!(!calls.iter().any(|c| matches!(c, OpCall::Create(_))));
        assert_eq!(
            calls.last(),
            Some(&OpCall::Start("old-container-id".to_string()))
        );
    }

    #[tokio::test]
    async fn recreate_refuses_auto_remove_container_before_touching_it() {
        let mut ops = MockRecreateOps::new("one-off", ContainerStateStatusEnum::RUNNING);
        ops.raw.host_config = Some(HostConfig {
            auto_remove: Some(true),
            ..Default::default()
        });

        let err = edit_recreate_with_ops(&ops, "old-container-id", &ContainerEditSpec::default())
            .await
            .expect_err("--rm containers cannot be rolled back");
        assert_eq!(err.code, "RECREATE_AUTO_REMOVE");
        assert_eq!(
            ops.recorded_calls(),
            vec![OpCall::Inspect("old-container-id".to_string())]
        );
    }
}
