pub mod builds_networks;
pub mod client;
pub mod containers;
pub mod events;
pub mod images_volumes;
pub mod import;
pub mod logs_exec;
pub mod mtls_relay;
pub mod named_pipe_bridge;
pub mod port_forward;
pub mod registry_auth;
pub mod volume_backup;
pub mod wsl_bridge;

pub use builds_networks::{
    apply_build_stream_line, build_context_tar, cancel_build, check_network_deletable,
    create_docker_network, create_network, delete_builds, get_build_details, get_build_logs,
    is_built_in_network_name, is_path_ignored, list_active_builds, list_buildkit_cache,
    list_buildkit_cache_entries, list_builds, list_docker_networks, list_networks,
    normalize_buildkit_cache_entry, normalize_network_summary, parse_dockerignore,
    parse_network_remove_error, prune_buildkit_cache, prune_buildkit_cache_entries,
    prune_docker_networks, prune_unused_networks, remove_docker_network,
    remove_docker_networks_bulk, remove_network, remove_networks_bulk, run_image_build,
    run_image_build_with_cancel, start_image_build, validate_cidr, validate_create_network_spec,
    ActiveBuildEntry, BuildCachePruneResult, BuildDetailsResponse, BuildImageSpec,
    BuildProgressEvent, BulkNetworkRemoveResult, CreateNetworkSpec, DockerIgnoreRule,
    NetworkPruneResult, NetworkRemoveFailure, ALLOWED_NETWORK_DRIVERS, BUILD_PROGRESS_EVENT,
    BUILT_IN_NETWORKS,
};
pub use client::{
    is_docker_desktop_endpoint, parse_local_docker_host, BackoffPolicy, DockerClient,
    DockerClientConfig, EngineLifecycleState, EngineStatus, DEFAULT_KEEL_PIPE,
    DOCKER_DESKTOP_LINUX_PIPE, DOCKER_ENGINE_ALIAS_PIPE, KEEL_PIPE_ENV_VAR,
};
pub use containers::{
    compose_down, compose_group_action, compose_up, create_container, edit_recreate,
    group_compose_stacks, inspect_container, is_secret_env_key, is_windows_ntfs_bind_path,
    list_compose_stacks, list_containers, parse_env_entries, parse_mount_entry,
    parse_rename_conflict, pause_container, remove_container, rename_container, restart_container,
    separate_named_volumes, start_container, stop_container, unpause_container,
    ComposeActionFailure, ComposeActionResult, ComposeGroupAction, ComposeUpSpec,
    ContainerEditSpec, CreateContainerSpec, RecreateResult,
};
pub use events::{
    normalize_docker_event, should_notify_offline, spawn_event_watcher,
    spawn_event_watcher_with_offline_hook, DockerEventBus, EventWatcherHandle, OfflineCallback,
    OfflineNotifyState, DEFAULT_EVENT_BUS_CAPACITY, DEFAULT_OFFLINE_FAILURE_THRESHOLD,
};
pub use images_volumes::{
    extract_blocking_containers, list_images, list_volumes, map_push_error,
    normalize_image_summary, normalize_volume_summary, parse_image_remove_conflict,
    parse_volume_remove_conflict, prune_reclaimable, pull_image, push_image, remove_image,
    remove_image_tags, remove_volume, resolve_push_credentials, tag_image, PruneOptions,
    PruneSummary, PullImageResult, PullProgressEvent, PushCancellationRegistry, PushImageRequest,
    PushImageResult, PushProgressEvent, RegistryAuth, ResolvedPushAuth, DOCKER_PUSH_PROGRESS_EVENT,
};
pub use import::ImportCancellationRegistry;
pub use logs_exec::{
    detect_log_severity, get_container_logs_snapshot, is_container_not_running_error,
    is_missing_shell_error, map_exec_error, normalize_exec_shell, parse_docker_timestamp,
    resize_exec_session, start_container_logs, start_exec_session, stop_container_logs,
    stop_exec_session, stop_stream, strip_ansi_codes, write_exec_stdin, ExecOutputEvent,
    ExecSessionInfo, ExecStatusEvent, LogBatchEvent, LogBatcher, LogLine, LogRingBuffer,
    LogSeverity, LogStreamKind, LogStreamStatusEvent, LogsExecManager, StartLogsResponse,
    ALLOWED_EXEC_SHELLS, CONTAINER_LOGS_EVENT, CONTAINER_LOGS_STATUS_EVENT, DEFAULT_EXEC_SHELL,
    DEFAULT_LOG_TAIL_LINES, EXEC_OUTPUT_EVENT, EXEC_STATUS_EVENT, LOG_BATCH_INTERVAL_MS,
    LOG_BATCH_MAX_LINES, MAX_LOG_RING_LINES,
};
pub use mtls_relay::{
    classify_initial_http_bytes, dial_or_recover_mtls, proxy_bidirectional,
    proxy_http_stdio_fallback, proxy_http_stream_with_head_guard, proxy_raw_stdio_child,
    reap_child_bounded, start_db_mtls_relay, DockerMtlsRelayManager, MtlsMaterial,
    MtlsRelayEndpoint, PersistentMtlsRelayHandle, UpstreamHeadVerdict, CHILD_REAP_TIMEOUT,
    MTLS_DIAL_TIMEOUT, WSL_RELAY_DIR,
};
pub use named_pipe_bridge::{
    abort_named_pipe_wake, active_named_pipe_connections, ensure_named_pipe_bridge,
    ensure_named_pipe_bridge_with_wake, external_named_pipe_connections, format_http_503_json,
    is_named_pipe_bridge_running, is_named_pipe_sleeping, is_named_pipe_waking,
    set_named_pipe_sleeping, stop_named_pipe_bridge, NamedPipeBridgeConfig, NamedPipeBridgeHandle,
    PipeWakeCallback, WakeCoordinator, KEEL_NAMED_PIPE_WIN, MAX_CONCURRENT_PIPE_CONNECTIONS,
    WAKE_ENGINE_TIMEOUT,
};
pub use port_forward::{extract_forwardable_tcp_ports, ContainerPortForwarder, PublishedTcpPort};
pub use registry_auth::{
    default_registry_label, encode_registry_config_map, extract_registry_server,
    is_registry_unauthorized_message, keyring_account_key, map_registry_unauthorized_error,
    normalize_server_address, registry_list_profiles, registry_login, registry_logout,
    InMemorySecretStore, KeyringSecretStore, RegistryAuthManager, RegistryLoginInput,
    RegistrySecretStore, DOCKER_HUB_SERVER, KEYRING_SERVICE_NAME,
};
pub use wsl_bridge::{
    active_wsl_bridge_distro, discover_docker_wsl_distro, discover_docker_wsl_distro_for_mode,
    discover_docker_wsl_distro_outcome_for_mode, docker_desktop_exe_exists,
    ensure_wsl_docker_bridge, ensure_wsl_docker_bridge_for_mode, stop_wsl_docker_bridge,
    terminate_wsl_distro, touch_dockerd_stop_sentinel, DistroCapabilities, DistroDiscoveryOutcome,
    RelayBackend, WSL_BRIDGE_PORT, WSL_BRIDGE_URL, WSL_DOCKERD_STOP_SENTINEL,
};
