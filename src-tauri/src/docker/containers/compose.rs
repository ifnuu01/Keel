use super::{
    create_container, list_containers, normalize_container_summary, pause_container,
    remove_container, restart_container, start_container, stop_container, unpause_container,
    ComposeActionFailure, ComposeActionResult, ComposeGroupAction, ComposeUpSpec,
    COMPOSE_PROJECT_LABEL, COMPOSE_SERVICE_LABEL, COMPOSE_WORKING_DIR_LABEL,
};
use crate::contracts::{
    ComposeStackSummary, ContainerState, ContainerSummary, KeelError, KeelResult,
};
use crate::docker::client::{map_bollard_error, DockerClient};
use bollard::container::ListContainersOptions;
use std::collections::{BTreeMap, HashMap};

/// Groups containers that share `com.docker.compose.project` into [`ComposeStackSummary`] entries.
pub fn group_compose_stacks(
    containers: &[ContainerSummary],
    working_dirs: &HashMap<String, String>,
) -> Vec<ComposeStackSummary> {
    let mut grouped: BTreeMap<String, Vec<ContainerSummary>> = BTreeMap::new();

    for container in containers {
        if let Some(project) = &container.compose_project {
            if !project.trim().is_empty() {
                grouped
                    .entry(project.clone())
                    .or_default()
                    .push(container.clone());
            }
        }
    }

    grouped
        .into_iter()
        .map(|(project, mut items)| {
            items.sort_by(|a, b| a.name.cmp(&b.name));
            let total_services = items.len();
            let running_services = items
                .iter()
                .filter(|c| c.state == ContainerState::Running)
                .count();
            let working_dir = working_dirs.get(&project).cloned();

            ComposeStackSummary {
                project,
                working_dir,
                total_services,
                running_services,
                containers: items,
            }
        })
        .collect()
}

pub async fn list_compose_stacks(
    client: &DockerClient,
    all: bool,
) -> KeelResult<Vec<ComposeStackSummary>> {
    let options = ListContainersOptions::<String> {
        all,
        ..Default::default()
    };

    let raw = client
        .docker()
        .list_containers(Some(options))
        .await
        .map_err(|err| map_bollard_error("list_compose_stacks", err))?;

    let mut working_dirs: HashMap<String, String> = HashMap::new();
    let mut summaries = Vec::with_capacity(raw.len());

    for item in raw {
        if let Some(labels) = &item.labels {
            if let (Some(project), Some(dir)) = (
                labels.get(COMPOSE_PROJECT_LABEL),
                labels.get(COMPOSE_WORKING_DIR_LABEL),
            ) {
                working_dirs
                    .entry(project.clone())
                    .or_insert_with(|| dir.clone());
            }
        }
        summaries.push(normalize_container_summary(item));
    }

    Ok(group_compose_stacks(&summaries, &working_dirs))
}

/// Creates and starts all containers defined in a [`ComposeUpSpec`], attaching Compose labels.
pub async fn compose_up(
    client: &DockerClient,
    spec: &ComposeUpSpec,
) -> KeelResult<ComposeActionResult> {
    if spec.project.trim().is_empty() {
        return Err(KeelError::new(
            "INVALID_COMPOSE_PROJECT",
            "Compose project name cannot be empty",
        ));
    }

    let mut succeeded = Vec::new();
    let mut failed = Vec::new();

    for service in &spec.services {
        let mut labeled = service.clone();
        labeled
            .labels
            .insert(COMPOSE_PROJECT_LABEL.to_string(), spec.project.clone());
        if let Some(dir) = &spec.working_dir {
            labeled
                .labels
                .insert(COMPOSE_WORKING_DIR_LABEL.to_string(), dir.clone());
        }
        let service_name = labeled
            .labels
            .get(COMPOSE_SERVICE_LABEL)
            .cloned()
            .or_else(|| labeled.name.clone())
            .unwrap_or_else(|| labeled.image.clone());
        labeled
            .labels
            .entry(COMPOSE_SERVICE_LABEL.to_string())
            .or_insert_with(|| service_name.clone());

        match create_container(client, &labeled).await {
            Ok(id) => match start_container(client, &id).await {
                Ok(()) => succeeded.push(id),
                Err(error) => failed.push(ComposeActionFailure {
                    container_id: id,
                    container_name: service_name,
                    error,
                }),
            },
            Err(error) => failed.push(ComposeActionFailure {
                container_id: String::new(),
                container_name: service_name,
                error,
            }),
        }
    }

    Ok(ComposeActionResult {
        project: spec.project.clone(),
        action: "compose_up".to_string(),
        succeeded,
        failed,
    })
}

/// Applies a batch lifecycle action (`start_all`, `stop_all`, `restart_all`, `pause_all`, `unpause_all`)
/// to every container belonging to the given Compose project.
pub async fn compose_group_action(
    client: &DockerClient,
    project: &str,
    action: ComposeGroupAction,
) -> KeelResult<ComposeActionResult> {
    let containers = list_containers(client, true).await?;
    let targets: Vec<ContainerSummary> = containers
        .into_iter()
        .filter(|c| c.compose_project.as_deref() == Some(project))
        .collect();

    if targets.is_empty() {
        return Err(KeelError::new(
            "COMPOSE_PROJECT_NOT_FOUND",
            format!("No containers found for Compose project '{project}'"),
        ));
    }

    let mut succeeded = Vec::new();
    let mut failed = Vec::new();

    for container in targets {
        let outcome = match action {
            ComposeGroupAction::StartAll => start_container(client, &container.id).await,
            ComposeGroupAction::StopAll => stop_container(client, &container.id, Some(10)).await,
            ComposeGroupAction::RestartAll => {
                restart_container(client, &container.id, Some(10)).await
            }
            ComposeGroupAction::PauseAll => pause_container(client, &container.id).await,
            ComposeGroupAction::UnpauseAll => unpause_container(client, &container.id).await,
        };

        match outcome {
            Ok(()) => succeeded.push(container.id),
            Err(error) => failed.push(ComposeActionFailure {
                container_id: container.id,
                container_name: container.name,
                error,
            }),
        }
    }

    Ok(ComposeActionResult {
        project: project.to_string(),
        action: action.as_str().to_string(),
        succeeded,
        failed,
    })
}

/// Stops and removes all containers belonging to a Compose project.
pub async fn compose_down(
    client: &DockerClient,
    project: &str,
    remove_volumes: bool,
) -> KeelResult<ComposeActionResult> {
    let containers = list_containers(client, true).await?;
    let targets: Vec<ContainerSummary> = containers
        .into_iter()
        .filter(|c| c.compose_project.as_deref() == Some(project))
        .collect();

    if targets.is_empty() {
        return Err(KeelError::new(
            "COMPOSE_PROJECT_NOT_FOUND",
            format!("No containers found for Compose project '{project}'"),
        ));
    }

    let mut succeeded = Vec::new();
    let mut failed = Vec::new();

    for container in targets {
        if container.state == ContainerState::Paused {
            let _ = unpause_container(client, &container.id).await;
        }
        if matches!(
            container.state,
            ContainerState::Running | ContainerState::Paused | ContainerState::Restarting
        ) {
            if let Err(error) = stop_container(client, &container.id, Some(10)).await {
                failed.push(ComposeActionFailure {
                    container_id: container.id,
                    container_name: container.name,
                    error,
                });
                continue;
            }
        }

        match remove_container(client, &container.id, true, remove_volumes).await {
            Ok(()) => succeeded.push(container.id),
            Err(error) => failed.push(ComposeActionFailure {
                container_id: container.id,
                container_name: container.name,
                error,
            }),
        }
    }

    Ok(ComposeActionResult {
        project: project.to_string(),
        action: "compose_down".to_string(),
        succeeded,
        failed,
    })
}
