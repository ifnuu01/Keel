use super::{
    BulkNetworkRemoveResult, CreateNetworkSpec, NetworkPruneResult, NetworkRemoveFailure,
    ALLOWED_NETWORK_DRIVERS, BUILT_IN_NETWORKS,
};
use crate::contracts::{KeelError, KeelResult, NetworkEndpoint, NetworkSummary};
use crate::docker::client::{map_bollard_error, DockerClient};
use bollard::errors::Error as BollardError;
use bollard::models::{Ipam, IpamConfig, Network};
use bollard::network::{
    CreateNetworkOptions, InspectNetworkOptions, ListNetworksOptions, PruneNetworksOptions,
};
use std::net::IpAddr;
use tracing::{info, warn};

/// Returns true if the network name is a protected built-in Docker network (`bridge`, `host`, `none`).
pub fn is_built_in_network_name(name: &str) -> bool {
    let lowered = name.trim().to_ascii_lowercase();
    BUILT_IN_NETWORKS.iter().any(|builtin| *builtin == lowered)
}

/// Validates an IPv4 or IPv6 CIDR subnet string (e.g. `172.28.0.0/16` or `fd00:keel::/64`).
pub fn validate_cidr(cidr: &str) -> KeelResult<()> {
    let trimmed = cidr.trim();
    let Some((ip_part, prefix_part)) = trimmed.split_once('/') else {
        return Err(KeelError::new(
            "INVALID_CIDR",
            format!("Invalid CIDR subnet '{trimmed}'. Expected format like 172.28.0.0/16."),
        ));
    };

    if prefix_part.contains('/') || prefix_part.is_empty() {
        return Err(KeelError::new(
            "INVALID_CIDR",
            format!("Invalid CIDR prefix in '{trimmed}'."),
        ));
    }

    let ip: IpAddr = ip_part.parse().map_err(|_| {
        KeelError::new(
            "INVALID_CIDR",
            format!("Invalid IP address '{ip_part}' in CIDR subnet '{trimmed}'."),
        )
    })?;

    let prefix: u8 = prefix_part.parse().map_err(|_| {
        KeelError::new(
            "INVALID_CIDR",
            format!("Invalid prefix length '{prefix_part}' in CIDR subnet '{trimmed}'."),
        )
    })?;

    let max_prefix = match ip {
        IpAddr::V4(_) => 32,
        IpAddr::V6(_) => 128,
    };

    if prefix > max_prefix {
        return Err(KeelError::new(
            "INVALID_CIDR",
            format!(
                "CIDR prefix '/{prefix}' exceeds maximum '/{max_prefix}' for subnet '{trimmed}'."
            ),
        ));
    }

    Ok(())
}

/// Validates a [`CreateNetworkSpec`] before sending any request to Docker Engine.
pub fn validate_create_network_spec(spec: &CreateNetworkSpec) -> KeelResult<()> {
    let name = spec.name.trim();
    if name.is_empty() {
        return Err(KeelError::new(
            "INVALID_NETWORK_NAME",
            "Network name cannot be empty.",
        ));
    }
    if name.chars().any(char::is_whitespace) {
        return Err(KeelError::new(
            "INVALID_NETWORK_NAME",
            "Network name cannot contain whitespace.",
        ));
    }
    if is_built_in_network_name(name) {
        return Err(KeelError::new(
            "INVALID_NETWORK_NAME",
            format!("'{name}' is a reserved built-in Docker network name."),
        ));
    }

    let driver = spec.driver.trim().to_ascii_lowercase();
    if !ALLOWED_NETWORK_DRIVERS.contains(&driver.as_str()) {
        return Err(KeelError::new(
            "INVALID_NETWORK_DRIVER",
            format!("Unsupported network driver '{}'.", spec.driver),
        ));
    }

    if let Some(subnet) = spec
        .subnet
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        validate_cidr(subnet)?;
    }

    if let Some(gateway) = spec
        .gateway
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        if gateway.parse::<IpAddr>().is_err() {
            return Err(KeelError::new(
                "INVALID_GATEWAY",
                format!("Invalid gateway IP address '{gateway}'."),
            ));
        }
        let has_subnet = spec
            .subnet
            .as_deref()
            .map(str::trim)
            .is_some_and(|s| !s.is_empty());
        if !has_subnet {
            return Err(KeelError::new(
                "INVALID_GATEWAY",
                "A CIDR subnet is required when specifying a custom gateway.",
            ));
        }
    }

    Ok(())
}

/// Normalizes a Bollard `Network` into Keel's [`NetworkSummary`].
pub fn normalize_network_summary(raw: &Network) -> NetworkSummary {
    let name = raw.name.clone().unwrap_or_default();
    let is_built_in = is_built_in_network_name(&name);

    let (subnet, gateway) = raw
        .ipam
        .as_ref()
        .and_then(|ipam| ipam.config.as_ref())
        .and_then(|configs| configs.first())
        .map_or((None, None), |cfg| {
            (
                cfg.subnet.clone().filter(|s| !s.trim().is_empty()),
                cfg.gateway.clone().filter(|s| !s.trim().is_empty()),
            )
        });

    let mut endpoints: Vec<NetworkEndpoint> = raw.containers.as_ref().map_or_default(|map| {
        map.iter()
            .map(|(cid, endpoint)| NetworkEndpoint {
                container_id: cid.clone(),
                container_name: endpoint
                    .name
                    .clone()
                    .unwrap_or_else(|| cid.chars().take(12).collect()),
                ipv4_address: endpoint
                    .ipv4_address
                    .clone()
                    .unwrap_or_default()
                    .split('/')
                    .next()
                    .unwrap_or("")
                    .to_string(),
            })
            .collect()
    });

    endpoints.sort_by(|a, b| a.container_name.cmp(&b.container_name));

    NetworkSummary {
        id: raw.id.clone().unwrap_or_default(),
        name,
        driver: raw
            .driver
            .clone()
            .filter(|s| !s.trim().is_empty())
            .unwrap_or_else(|| "bridge".to_string()),
        scope: raw
            .scope
            .clone()
            .filter(|s| !s.trim().is_empty())
            .unwrap_or_else(|| "local".to_string()),
        subnet,
        gateway,
        is_built_in,
        endpoints,
    }
}

/// Enforces `409` delete protection for built-in networks and networks with active endpoints.
pub fn check_network_deletable(network: &NetworkSummary) -> KeelResult<()> {
    if network.is_built_in || is_built_in_network_name(&network.name) {
        return Err(KeelError::with_detail(
            "BUILTIN_NETWORK_PROTECTED",
            format!("Built-in network '{}' cannot be deleted.", network.name),
            "Docker requires bridge, host, and none networks for engine operation.",
        ));
    }

    if !network.endpoints.is_empty() {
        let names: Vec<&str> = network
            .endpoints
            .iter()
            .map(|ep| ep.container_name.as_str())
            .collect();
        let joined = names.join(", ");
        return Err(KeelError::with_detail(
            "NETWORK_IN_USE",
            format!(
                "Network '{}' has {} active container(s): {}",
                network.name,
                network.endpoints.len(),
                joined
            ),
            format!("Disconnect or stop attached endpoints ({joined}) before deleting."),
        ));
    }

    Ok(())
}

/// Maps Docker 409/403 network removal errors into structured [`KeelError`] codes.
pub fn parse_network_remove_error(network_ref: &str, err: BollardError) -> KeelError {
    if let BollardError::DockerResponseServerError {
        status_code: 409 | 403,
        ref message,
    } = err
    {
        let lowered = message.to_ascii_lowercase();
        if lowered.contains("pre-defined")
            || lowered.contains("predefined")
            || lowered.contains("cannot be removed")
        {
            return KeelError::with_detail(
                "BUILTIN_NETWORK_PROTECTED",
                format!("Built-in network '{network_ref}' cannot be deleted."),
                message.clone(),
            );
        }
        return KeelError::with_detail(
            "NETWORK_IN_USE",
            format!("Network '{network_ref}' is currently in use by active endpoints."),
            message.clone(),
        );
    }

    map_bollard_error("remove_network", err)
}

/// Lists all Docker networks normalized with subnet, gateway, built-in status, and attached endpoints.
pub async fn list_docker_networks(client: &DockerClient) -> KeelResult<Vec<NetworkSummary>> {
    let raw_networks = client
        .docker()
        .list_networks(None::<ListNetworksOptions<String>>)
        .await
        .map_err(|err| map_bollard_error("list_networks", err))?;

    let mut networks: Vec<NetworkSummary> =
        raw_networks.iter().map(normalize_network_summary).collect();

    networks.sort_by(|a, b| {
        b.is_built_in
            .cmp(&a.is_built_in)
            .then_with(|| a.name.cmp(&b.name))
    });
    Ok(networks)
}

/// Creates a Docker network after validating name, driver, subnet CIDR, and gateway.
pub async fn create_docker_network(
    client: &DockerClient,
    spec: &CreateNetworkSpec,
) -> KeelResult<NetworkSummary> {
    validate_create_network_spec(spec)?;

    let subnet = spec
        .subnet
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(ToString::to_string);
    let gateway = spec
        .gateway
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(ToString::to_string);

    let ipam = if subnet.is_some() || gateway.is_some() {
        Ipam {
            driver: Some("default".to_string()),
            config: Some(vec![IpamConfig {
                subnet,
                gateway,
                ..Default::default()
            }]),
            options: None,
        }
    } else {
        Ipam::default()
    };

    let options = CreateNetworkOptions {
        name: spec.name.trim().to_string(),
        check_duplicate: true,
        driver: spec.driver.trim().to_ascii_lowercase(),
        internal: spec.internal,
        attachable: spec.attachable,
        ipam,
        ..Default::default()
    };

    let created = client
        .docker()
        .create_network(options)
        .await
        .map_err(|err| map_bollard_error("create_network", err))?;

    let network_id = if created.id.trim().is_empty() {
        spec.name.trim().to_string()
    } else {
        created.id
    };
    let inspected = client
        .docker()
        .inspect_network(&network_id, None::<InspectNetworkOptions<String>>)
        .await
        .map_err(|err| map_bollard_error("inspect_network", err))?;

    Ok(normalize_network_summary(&inspected))
}

/// Removes a Docker network with strict 409 protection for built-in and active networks.
pub async fn remove_docker_network(client: &DockerClient, network_id: &str) -> KeelResult<()> {
    let trimmed = network_id.trim();
    if trimmed.is_empty() {
        return Err(KeelError::new(
            "INVALID_NETWORK_ID",
            "Network ID cannot be empty.",
        ));
    }

    if is_built_in_network_name(trimmed) {
        return Err(KeelError::with_detail(
            "BUILTIN_NETWORK_PROTECTED",
            format!("Built-in network '{trimmed}' cannot be deleted."),
            "Docker requires bridge, host, and none networks for engine operation.",
        ));
    }

    // Inspect first to enforce 409 built-in and active-endpoint protection with exact container names
    let inspected = client
        .docker()
        .inspect_network(trimmed, None::<InspectNetworkOptions<String>>)
        .await
        .map_err(|err| map_bollard_error("inspect_network", err))?;
    let summary = normalize_network_summary(&inspected);
    check_network_deletable(&summary)?;

    client
        .docker()
        .remove_network(trimmed)
        .await
        .map_err(|err| parse_network_remove_error(&summary.name, err))?;

    info!(network_id = %summary.id, network_name = %summary.name, "Removed Docker network");
    Ok(())
}

/// Bulk-removes multiple networks, enforcing built-in & active-endpoint protection per network.
pub async fn remove_docker_networks_bulk(
    client: &DockerClient,
    network_ids: &[String],
) -> BulkNetworkRemoveResult {
    let mut result = BulkNetworkRemoveResult::default();
    for id in network_ids {
        match remove_docker_network(client, id).await {
            Ok(()) => result.removed_ids.push(id.clone()),
            Err(err) => {
                warn!(network_id = %id, code = %err.code, "Skipped network during bulk remove");
                result.failures.push(NetworkRemoveFailure {
                    network_id: id.clone(),
                    code: err.code,
                    message: err.message,
                    detail: err.detail,
                });
            }
        }
    }
    result
}

/// Prunes unused user-defined Docker networks.
pub async fn prune_docker_networks(client: &DockerClient) -> KeelResult<NetworkPruneResult> {
    let response = client
        .docker()
        .prune_networks(None::<PruneNetworksOptions<String>>)
        .await
        .map_err(|err| map_bollard_error("prune_networks", err))?;

    let networks_deleted = response.networks_deleted.unwrap_or_default();
    info!(
        count = networks_deleted.len(),
        "Pruned unused Docker networks"
    );
    Ok(NetworkPruneResult { networks_deleted })
}
