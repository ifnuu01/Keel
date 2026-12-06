mod compose;
mod lifecycle;

pub use compose::*;
pub use lifecycle::*;

use crate::contracts::{EnvEntry, KeelError, MountEntry, PortBinding};
use serde::{Deserialize, Serialize};
use std::collections::HashMap;

pub const COMPOSE_PROJECT_LABEL: &str = "com.docker.compose.project";
pub const COMPOSE_SERVICE_LABEL: &str = "com.docker.compose.service";
pub const COMPOSE_WORKING_DIR_LABEL: &str = "com.docker.compose.project.working_dir";

const SECRET_ENV_KEYWORDS: [&str; 4] = ["PASSWORD", "SECRET", "TOKEN", "KEY"];

/// Specification for creating a new Docker container.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CreateContainerSpec {
    pub name: Option<String>,
    pub image: String,
    pub cmd: Option<Vec<String>>,
    pub entrypoint: Option<Vec<String>>,
    pub working_dir: Option<String>,
    pub env: Vec<EnvEntry>,
    pub ports: Vec<PortBinding>,
    pub mounts: Vec<MountEntry>,
    pub restart_policy: Option<String>,
    pub labels: HashMap<String, String>,
    pub networks: Vec<String>,
}

impl std::fmt::Debug for CreateContainerSpec {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let safe_env: Vec<String> = self
            .env
            .iter()
            .map(|e| {
                if e.is_secret || is_secret_env_key(&e.key) {
                    format!("{}=<redacted>", e.key)
                } else {
                    format!("{}={}", e.key, e.value)
                }
            })
            .collect();

        f.debug_struct("CreateContainerSpec")
            .field("name", &self.name)
            .field("image", &self.image)
            .field("cmd", &self.cmd)
            .field("working_dir", &self.working_dir)
            .field("env", &safe_env)
            .field("ports", &self.ports)
            .field("mounts", &self.mounts)
            .field("restart_policy", &self.restart_policy)
            .field("networks", &self.networks)
            .finish_non_exhaustive()
    }
}

/// Mutable fields applied during an `edit_recreate` operation.
/// Existing Named Volumes, bind mounts, and networks are preserved automatically.
#[derive(Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ContainerEditSpec {
    pub name: Option<String>,
    pub image: Option<String>,
    pub cmd: Option<Vec<String>>,
    pub env: Option<Vec<EnvEntry>>,
    pub ports: Option<Vec<PortBinding>>,
    pub restart_policy: Option<String>,
}

impl std::fmt::Debug for ContainerEditSpec {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let safe_env = self.env.as_ref().map(|entries| {
            entries
                .iter()
                .map(|e| {
                    if e.is_secret || is_secret_env_key(&e.key) {
                        format!("{}=<redacted>", e.key)
                    } else {
                        format!("{}={}", e.key, e.value)
                    }
                })
                .collect::<Vec<String>>()
        });

        f.debug_struct("ContainerEditSpec")
            .field("name", &self.name)
            .field("image", &self.image)
            .field("cmd", &self.cmd)
            .field("env", &safe_env)
            .field("ports", &self.ports)
            .field("restart_policy", &self.restart_policy)
            .finish()
    }
}

/// Outcome of an `edit_recreate` container replacement.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RecreateResult {
    pub old_container_id: String,
    pub new_container_id: String,
    pub name: String,
    pub preserved_volumes: Vec<String>,
    pub reattached_networks: Vec<String>,
}

/// Batch lifecycle action targeting all containers in a Docker Compose project.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum ComposeGroupAction {
    StartAll,
    StopAll,
    RestartAll,
    PauseAll,
    UnpauseAll,
}

impl ComposeGroupAction {
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::StartAll => "start_all",
            Self::StopAll => "stop_all",
            Self::RestartAll => "restart_all",
            Self::PauseAll => "pause_all",
            Self::UnpauseAll => "unpause_all",
        }
    }
}

/// Specification for bringing up a Compose project stack programmatically.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ComposeUpSpec {
    pub project: String,
    pub working_dir: Option<String>,
    pub services: Vec<CreateContainerSpec>,
}

/// Per-container error entry inside a Compose batch operation.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ComposeActionFailure {
    pub container_id: String,
    pub container_name: String,
    pub error: KeelError,
}

/// Aggregated result for `compose_up`, `compose_group_action`, and `compose_down`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ComposeActionResult {
    pub project: String,
    pub action: String,
    pub succeeded: Vec<String>,
    pub failed: Vec<ComposeActionFailure>,
}

#[cfg(test)]
mod tests;
