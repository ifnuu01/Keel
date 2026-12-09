mod builds;
mod commands;
mod grpc_stream;
mod history_db;
mod networks;
mod status_blob;

use crate::contracts::{BuildRecord, BuildStep};
use serde::{Deserialize, Serialize};
use std::collections::HashMap;

pub use builds::{
    apply_build_stream_line, build_context_tar, is_oom_build_error, is_path_ignored,
    list_buildkit_cache_entries, normalize_buildkit_cache_entry, parse_builder_prune_output,
    parse_dockerignore, prune_buildkit_cache_entries, run_image_build, run_image_build_with_cancel,
    DockerIgnoreRule, MAX_BUILD_LOG_LINES,
};
pub use commands::*;
pub use grpc_stream::{
    emit_active_builds_changed, spawn_buildkit_history_watcher, ACTIVE_BUILDS_CHANGED_EVENT,
    CLI_BUILD_PROGRESS_EVENT,
};
pub use history_db::{
    fetch_buildkit_cli_history, is_same_build_window, load_persisted_build_history,
    merge_build_history, parse_buildkit_history_db, persist_build_history_atomic,
};
pub use networks::{
    check_network_deletable, create_docker_network, is_built_in_network_name, list_docker_networks,
    normalize_network_summary, parse_network_remove_error, prune_docker_networks,
    remove_docker_network, remove_docker_networks_bulk, validate_cidr,
    validate_create_network_spec,
};
pub use status_blob::{
    decode_status_blob, decode_status_blob_with_activity, fetch_cli_build_details,
    fetch_status_blob_details, is_cli_build_stale, load_dismissed_cli_builds,
    record_dismissed_cli_builds, validate_sha256_digest,
};

pub const BUILT_IN_NETWORKS: [&str; 3] = ["bridge", "host", "none"];
pub const ALLOWED_NETWORK_DRIVERS: [&str; 5] = ["bridge", "overlay", "macvlan", "ipvlan", "host"];
pub const BUILD_PROGRESS_EVENT: &str = "keel://build-progress";

/// Full step breakdown and stdout/stderr logs for a single build record.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BuildDetailsResponse {
    pub steps: Vec<BuildStep>,
    pub logs: Vec<String>,
}

/// Live active build summary combining UI-started and CLI `BuildKit` builds.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ActiveBuildEntry {
    #[serde(flatten)]
    pub record: BuildRecord,
    pub can_cancel: bool,
    pub stale: bool,
    pub recent_logs: Vec<String>,
    pub last_activity_at: i64,
}

/// Input specification for triggering a Docker / `BuildKit` image build.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BuildImageSpec {
    pub tag: String,
    pub context_path: String,
    pub dockerfile: Option<String>,
    pub no_cache: bool,
    pub build_args: HashMap<String, String>,
}

/// Real-time progress event emitted over Tauri event bus during an image build.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BuildProgressEvent {
    pub build_id: String,
    pub line: String,
    pub step: Option<BuildStep>,
    pub status: crate::contracts::BuildStatus,
}

/// Global notification that the set of active builds changed (drives the `Active (N)` badge
/// and the Sidebar pulse on every page, not only on `/builds`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ActiveBuildsChangedEvent {
    /// `connected` | `disconnected` | `started` | `completed` | `deleted`.
    pub reason: String,
    pub build_id: Option<String>,
    /// `ui` or `cli` when `build_id` is set.
    pub source: Option<String>,
    /// Live UI builds + live CLI builds known to the backend right now.
    pub active_count: usize,
    /// `true` while the `BuildKit` `ListenBuildHistory` gRPC stream is open.
    pub stream_connected: bool,
    /// Final record for `completed`, so History can show it before `history.db` is re-read.
    pub record: Option<BuildRecord>,
}

/// Throttled live progress for a CLI `BuildKit` build (from `Control/Status`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CliBuildProgressEvent {
    pub build_id: String,
    pub steps: Vec<BuildStep>,
    /// Only the lines produced since the previous event for this build.
    pub lines: Vec<String>,
    pub cached_steps: u32,
    pub total_steps: u32,
    pub last_activity_at: i64,
}

/// Summary returned after pruning `BuildKit` cache entries.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BuildCachePruneResult {
    pub caches_deleted: usize,
    pub space_reclaimed_bytes: u64,
}

/// Input specification for creating a Docker network.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CreateNetworkSpec {
    pub name: String,
    pub driver: String,
    pub subnet: Option<String>,
    pub gateway: Option<String>,
    pub internal: bool,
    pub attachable: bool,
}

/// Result of pruning unused Docker networks.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct NetworkPruneResult {
    pub networks_deleted: Vec<String>,
}

/// Per-network failure item in a bulk delete operation.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct NetworkRemoveFailure {
    pub network_id: String,
    pub code: String,
    pub message: String,
    pub detail: Option<String>,
}

/// Summary returned from bulk network removal.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BulkNetworkRemoveResult {
    pub removed_ids: Vec<String>,
    pub failures: Vec<NetworkRemoveFailure>,
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::contracts::{BuildStatus, NetworkEndpoint, NetworkSummary};
    use std::path::PathBuf;
    use uuid::Uuid;

    fn create_temp_context(suffix: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "keel-build-context-test-{}-{}",
            suffix,
            Uuid::new_v4()
        ));
        let _ = std::fs::create_dir_all(&dir);
        dir
    }

    #[test]
    fn dockerignore_excludes_node_modules_target_and_logs_from_tar_context() {
        let dir = create_temp_context("dockerignore");
        std::fs::write(dir.join("Dockerfile"), "FROM node:20-alpine\nCOPY . .\n")
            .expect("write Dockerfile");
        std::fs::write(
            dir.join(".dockerignore"),
            "# ignore heavy dirs\nnode_modules\ntarget/\n*.log\n!important.log\n",
        )
        .expect("write .dockerignore");

        std::fs::create_dir_all(dir.join("src")).expect("mkdir src");
        std::fs::write(dir.join("src/index.ts"), "console.log('ok');").expect("write src");

        std::fs::create_dir_all(dir.join("node_modules/pkg")).expect("mkdir node_modules");
        std::fs::write(dir.join("node_modules/pkg/big.js"), "ignored").expect("write nm");

        std::fs::create_dir_all(dir.join("target/debug")).expect("mkdir target");
        std::fs::write(dir.join("target/debug/keel.exe"), "ignored").expect("write target");

        std::fs::write(dir.join("debug.log"), "ignored").expect("write debug.log");
        std::fs::write(dir.join("important.log"), "keep me").expect("write important.log");

        let (tar_bytes, included) =
            build_context_tar(&dir, "Dockerfile").expect("tar context builds");

        assert_ne!(tar_bytes, [0u8; 0]);
        assert!(included.contains(&"Dockerfile".to_string()));
        assert!(included.contains(&"src/index.ts".to_string()));
        assert!(included.contains(&"important.log".to_string()));
        assert!(!included.iter().any(|p| p.starts_with("node_modules/")));
        assert!(!included.iter().any(|p| p.starts_with("target/")));
        assert!(!included.contains(&"debug.log".to_string()));

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn missing_dockerfile_returns_actionable_error() {
        let dir = create_temp_context("missing-dockerfile");
        let err = build_context_tar(&dir, "Dockerfile.prod").expect_err("must fail");
        assert_eq!(err.code, "DOCKERFILE_NOT_FOUND");
        assert!(err.message.contains("Dockerfile not found at"));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn buildkit_stream_parser_tracks_steps_cached_and_durations() {
        let mut steps = Vec::new();
        apply_build_stream_line(
            &mut steps,
            "#1 [internal] load build definition from Dockerfile",
        );
        apply_build_stream_line(&mut steps, "#1 DONE 0.04s");
        apply_build_stream_line(&mut steps, "#2 [builder 1/2] COPY package.json ./");
        apply_build_stream_line(&mut steps, "#2 CACHED");
        apply_build_stream_line(&mut steps, "#3 [builder 2/2] RUN npm run build");
        apply_build_stream_line(&mut steps, "#3 DONE 2.35s");

        assert_eq!(steps.len(), 3);
        assert_eq!(steps[0].index, 1);
        assert_eq!(steps[0].status, BuildStatus::Succeeded);
        assert_eq!(steps[0].duration_ms, 40);

        assert_eq!(steps[1].index, 2);
        assert!(steps[1].cached);
        assert_eq!(steps[1].duration_ms, 0);
        assert_eq!(steps[1].status, BuildStatus::Succeeded);

        assert_eq!(steps[2].index, 3);
        assert!(!steps[2].cached);
        assert_eq!(steps[2].duration_ms, 2350);
        assert_eq!(steps[2].status, BuildStatus::Succeeded);
    }

    #[test]
    fn cidr_validation_accepts_valid_and_rejects_malformed_subnets() {
        assert!(validate_cidr("172.28.0.0/16").is_ok());
        assert!(validate_cidr("10.0.0.0/8").is_ok());
        assert!(validate_cidr("fd00:1234::/64").is_ok());

        assert_eq!(
            validate_cidr("172.28.0.0")
                .expect_err("missing prefix")
                .code,
            "INVALID_CIDR"
        );
        assert_eq!(
            validate_cidr("999.0.0.1/24").expect_err("bad octet").code,
            "INVALID_CIDR"
        );
        assert_eq!(
            validate_cidr("172.28.0.0/33")
                .expect_err("prefix > 32")
                .code,
            "INVALID_CIDR"
        );
        assert_eq!(
            validate_cidr("not-a-cidr/16").expect_err("bad ip").code,
            "INVALID_CIDR"
        );
    }

    #[test]
    fn create_network_spec_validation_enforces_name_driver_and_gateway_rules() {
        let valid = CreateNetworkSpec {
            name: "keel-app-net".to_string(),
            driver: "bridge".to_string(),
            subnet: Some("172.30.0.0/16".to_string()),
            gateway: Some("172.30.0.1".to_string()),
            internal: false,
            attachable: true,
        };
        assert!(validate_create_network_spec(&valid).is_ok());

        let reserved = CreateNetworkSpec {
            name: "bridge".to_string(),
            ..valid.clone()
        };
        assert_eq!(
            validate_create_network_spec(&reserved)
                .expect_err("reserved")
                .code,
            "INVALID_NETWORK_NAME"
        );

        let gateway_without_subnet = CreateNetworkSpec {
            subnet: None,
            gateway: Some("172.30.0.1".to_string()),
            ..valid
        };
        assert_eq!(
            validate_create_network_spec(&gateway_without_subnet)
                .expect_err("gw without subnet")
                .code,
            "INVALID_GATEWAY"
        );
    }

    #[test]
    fn built_in_and_in_use_networks_are_protected_from_deletion() {
        let builtin = NetworkSummary {
            id: "net-bridge".to_string(),
            name: "bridge".to_string(),
            driver: "bridge".to_string(),
            scope: "local".to_string(),
            subnet: Some("172.17.0.0/16".to_string()),
            gateway: Some("172.17.0.1".to_string()),
            is_built_in: true,
            endpoints: vec![],
        };
        let err = check_network_deletable(&builtin).expect_err("builtin protected");
        assert_eq!(err.code, "BUILTIN_NETWORK_PROTECTED");

        let active = NetworkSummary {
            id: "net-app".to_string(),
            name: "my-compose_default".to_string(),
            driver: "bridge".to_string(),
            scope: "local".to_string(),
            subnet: Some("172.22.0.0/16".to_string()),
            gateway: Some("172.22.0.1".to_string()),
            is_built_in: false,
            endpoints: vec![
                NetworkEndpoint {
                    container_id: "c1".to_string(),
                    container_name: "api-server".to_string(),
                    ipv4_address: "172.22.0.2".to_string(),
                },
                NetworkEndpoint {
                    container_id: "c2".to_string(),
                    container_name: "postgres-db".to_string(),
                    ipv4_address: "172.22.0.3".to_string(),
                },
            ],
        };
        let err = check_network_deletable(&active).expect_err("active network protected");
        assert_eq!(err.code, "NETWORK_IN_USE");
        assert!(err.message.contains("api-server"));
        assert!(err.message.contains("postgres-db"));

        let idle_custom = NetworkSummary {
            endpoints: vec![],
            ..active
        };
        assert!(check_network_deletable(&idle_custom).is_ok());
    }

    #[test]
    fn parses_builder_prune_output_counts_and_reclaimed_bytes() {
        let sample = "ID\t\t\tRECLAIMABLE\nDeleted build cache objects:\nabc123\ndef456\nghi789\n\nTotal:\t128.5MB\n";
        let (count, bytes) = parse_builder_prune_output(sample);
        assert_eq!(count, 3);
        assert_eq!(bytes, Some((128.5 * 1024.0 * 1024.0) as u64));
    }
}
