use super::wsl_bridge::{active_wsl_bridge_url, WSL_BRIDGE_URL};
use crate::contracts::{EngineMode, KeelError, KeelResult};
use bollard::errors::Error as BollardError;
use bollard::{Docker, API_DEFAULT_VERSION};
use serde::{Deserialize, Serialize};
use std::time::Duration;
use tracing::warn;

/// Default Windows Named Pipe exposed by Keel's WSL2 Docker Engine bridge.
pub const DEFAULT_KEEL_PIPE: &str = "//./pipe/keel_docker_engine";

/// Optional legacy Docker Desktop compatibility Named Pipe alias.
pub const DOCKER_ENGINE_ALIAS_PIPE: &str = "//./pipe/docker_engine";

/// Docker Desktop Windows Linux-engine Named Pipe.
pub const DOCKER_DESKTOP_LINUX_PIPE: &str = "//./pipe/dockerDesktopLinuxEngine";

/// Environment variable allowing tests or advanced setups to override the Named Pipe path.
pub const KEEL_PIPE_ENV_VAR: &str = "KEEL_DOCKER_PIPE";

/// Default HTTP request timeout in seconds for Docker Engine calls.
pub const DEFAULT_TIMEOUT_SECS: u64 = 120;

const ENDPOINT_PROBE_TIMEOUT_MS: u64 = 1_500;

/// High-level lifecycle state of the Keel Docker Engine.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "camelCase")]
pub enum EngineLifecycleState {
    #[default]
    Stopped,
    Running,
    Sleeping,
    Waking,
}

/// Live Docker Engine connection status returned to the frontend and emitted via `engine:status`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct EngineStatus {
    pub connected: bool,
    pub active_pipe: String,
    pub endpoint: String,
    pub wsl_distro: Option<String>,
    pub message: Option<String>,
    #[serde(default)]
    pub state: EngineLifecycleState,
    #[serde(default)]
    pub woken_by_cli: bool,
}

impl EngineStatus {
    pub fn offline(wsl_distro: Option<String>, message: Option<String>) -> Self {
        Self {
            connected: false,
            active_pipe: String::new(),
            endpoint: String::new(),
            wsl_distro,
            message,
            state: EngineLifecycleState::Stopped,
            woken_by_cli: false,
        }
    }

    pub fn sleeping(distro: Option<String>) -> Self {
        Self {
            connected: false,
            active_pipe: DEFAULT_KEEL_PIPE.to_string(),
            endpoint: DEFAULT_KEEL_PIPE.to_string(),
            wsl_distro: distro,
            message: Some(
                "Engine sleeping — will wake automatically on next docker CLI command".to_string(),
            ),
            state: EngineLifecycleState::Sleeping,
            woken_by_cli: false,
        }
    }

    pub fn waking(distro: Option<String>) -> Self {
        Self {
            connected: false,
            active_pipe: DEFAULT_KEEL_PIPE.to_string(),
            endpoint: DEFAULT_KEEL_PIPE.to_string(),
            wsl_distro: distro,
            message: Some("Waking keel-wsl Docker Engine...".to_string()),
            state: EngineLifecycleState::Waking,
            woken_by_cli: false,
        }
    }
}

/// Exponential backoff configuration for `_ping` probes and event stream reconnects.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct BackoffPolicy {
    pub max_attempts: u32,
    pub initial_delay_ms: u64,
    pub max_delay_ms: u64,
}

impl Default for BackoffPolicy {
    fn default() -> Self {
        Self {
            max_attempts: 5,
            initial_delay_ms: 250,
            max_delay_ms: 4_000,
        }
    }
}

impl BackoffPolicy {
    pub fn new(max_attempts: u32, initial_delay_ms: u64, max_delay_ms: u64) -> Self {
        Self {
            max_attempts: max_attempts.max(1),
            initial_delay_ms: initial_delay_ms.max(1),
            max_delay_ms: max_delay_ms.max(initial_delay_ms.max(1)),
        }
    }

    /// Computes exponential delay for a 1-based attempt number, capped at `max_delay_ms`.
    pub fn delay_for_attempt(&self, attempt: u32) -> Duration {
        let exponent = attempt.saturating_sub(1).min(30);
        let multiplier = 1u64.checked_shl(exponent).unwrap_or(u64::MAX);
        let delay_ms = self
            .initial_delay_ms
            .saturating_mul(multiplier)
            .min(self.max_delay_ms);
        Duration::from_millis(delay_ms)
    }
}

/// Connection configuration for [`DockerClient`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DockerClientConfig {
    pub pipe_path: String,
    pub allow_docker_engine_alias: bool,
    pub engine_mode: EngineMode,
    pub timeout_secs: u64,
    pub backoff: BackoffPolicy,
}

impl Default for DockerClientConfig {
    fn default() -> Self {
        Self {
            pipe_path: DEFAULT_KEEL_PIPE.to_string(),
            allow_docker_engine_alias: false,
            engine_mode: EngineMode::Auto,
            timeout_secs: DEFAULT_TIMEOUT_SECS,
            backoff: BackoffPolicy::default(),
        }
    }
}

impl DockerClientConfig {
    /// Builds a config using `KEEL_DOCKER_PIPE` if set and non-empty, otherwise [`DEFAULT_KEEL_PIPE`].
    pub fn from_env() -> Self {
        let pipe_path = std::env::var(KEEL_PIPE_ENV_VAR)
            .ok()
            .map(|v| v.trim().to_string())
            .filter(|v| !v.is_empty())
            .unwrap_or_else(|| DEFAULT_KEEL_PIPE.to_string());

        Self {
            pipe_path,
            ..Self::default()
        }
    }

    pub fn with_pipe(pipe_path: impl Into<String>) -> Self {
        Self {
            pipe_path: pipe_path.into(),
            ..Self::default()
        }
    }

    #[must_use]
    pub fn with_docker_engine_alias(mut self, enabled: bool) -> Self {
        self.allow_docker_engine_alias = enabled;
        self
    }

    #[must_use]
    pub fn with_engine_mode(mut self, mode: EngineMode) -> Self {
        self.engine_mode = mode;
        self
    }

    #[must_use]
    pub fn with_timeout_secs(mut self, timeout_secs: u64) -> Self {
        self.timeout_secs = timeout_secs.max(1);
        self
    }

    #[must_use]
    pub fn with_backoff(mut self, backoff: BackoffPolicy) -> Self {
        self.backoff = backoff;
        self
    }

    /// Returns ordered Named Pipe paths to try when establishing a verified connection.
    pub fn candidate_pipes(&self) -> Vec<String> {
        match self.engine_mode {
            EngineMode::KeelIsolated => {
                if is_docker_desktop_endpoint(&self.pipe_path) {
                    vec![DEFAULT_KEEL_PIPE.to_string()]
                } else {
                    vec![self.pipe_path.clone()]
                }
            }
            EngineMode::Auto => {
                let mut pipes = vec![self.pipe_path.clone()];
                if self.allow_docker_engine_alias && self.pipe_path != DOCKER_ENGINE_ALIAS_PIPE {
                    pipes.push(DOCKER_ENGINE_ALIAS_PIPE.to_string());
                }
                pipes
            }
        }
    }

    /// Returns ordered local Docker Engine endpoints (Named Pipes + loopback HTTP bridge).
    /// Ignores remote `ssh://` or non-loopback `DOCKER_HOST` values.
    pub fn candidate_endpoints(&self) -> Vec<String> {
        let env_docker_host = std::env::var("DOCKER_HOST").ok();
        self.candidate_endpoints_with_docker_host(env_docker_host.as_deref())
    }

    /// Deterministic variant of [`Self::candidate_endpoints`] for unit testing without mutating env vars.
    pub fn candidate_endpoints_with_docker_host(&self, docker_host: Option<&str>) -> Vec<String> {
        let active_bridge = active_wsl_bridge_url();
        self.candidate_endpoints_with_options(docker_host, active_bridge.as_deref())
    }

    /// Deterministic variant of [`Self::candidate_endpoints`] accepting an explicit active bridge URL.
    pub fn candidate_endpoints_with_options(
        &self,
        docker_host: Option<&str>,
        active_bridge_url: Option<&str>,
    ) -> Vec<String> {
        let mut endpoints = Vec::new();
        let mut push_unique = |candidate: String| {
            let trimmed = candidate.trim().to_string();
            if !trimmed.is_empty() && !endpoints.iter().any(|existing| existing == &trimmed) {
                endpoints.push(trimmed);
            }
        };

        let active_bridge_url = active_bridge_url.map(str::trim).filter(|u| !u.is_empty());

        match self.engine_mode {
            EngineMode::KeelIsolated => {
                // Strictly isolated: never probe Docker Desktop pipes or DOCKER_HOST.
                if self.pipe_path != DEFAULT_KEEL_PIPE
                    && !is_docker_desktop_endpoint(&self.pipe_path)
                {
                    push_unique(self.pipe_path.clone());
                }
                push_unique(DEFAULT_KEEL_PIPE.to_string());
                // The bridge lives in this process. Without it nothing of Keel's listens on its
                // port, and in mirrored mode a dead port costs a full timeout at every launch.
                if let Some(bridge_url) = active_bridge_url {
                    push_unique(bridge_url.to_string());
                }
            }
            EngineMode::Auto => {
                if self.pipe_path != DEFAULT_KEEL_PIPE {
                    push_unique(self.pipe_path.clone());
                }

                if let Some(local_host) = docker_host.and_then(parse_local_docker_host) {
                    push_unique(local_host);
                }

                push_unique(DOCKER_ENGINE_ALIAS_PIPE.to_string());
                push_unique(DOCKER_DESKTOP_LINUX_PIPE.to_string());
                push_unique(DEFAULT_KEEL_PIPE.to_string());
                push_unique(active_bridge_url.unwrap_or(WSL_BRIDGE_URL).to_string());
            }
        }

        endpoints
    }
}

/// Returns true if an endpoint points to a Docker Desktop Named Pipe.
pub fn is_docker_desktop_endpoint(endpoint: &str) -> bool {
    let normalized = endpoint.trim().replace('\\', "/").to_ascii_lowercase();
    normalized.ends_with("/pipe/docker_engine")
        || normalized.ends_with("/pipe/dockerdesktoplinuxengine")
}

/// Validates and normalizes a `DOCKER_HOST` value, accepting only local Named Pipe and
/// loopback HTTP/TCP endpoints (`npipe://`, `tcp://127.0.0.1:...`, `http://127.0.0.1:...`,
/// `tcp://localhost:...`, `http://localhost:...`). Remote `ssh://` contexts are ignored.
pub fn parse_local_docker_host(raw: &str) -> Option<String> {
    let trimmed = raw.trim().trim_end_matches('/');
    if trimmed.is_empty() {
        return None;
    }

    let lower = trimmed.to_ascii_lowercase();
    if lower.starts_with("ssh://") {
        return None;
    }

    if lower.starts_with("npipe://") {
        let stripped = trimmed[8..].replace('\\', "/");
        if stripped.starts_with("//./pipe/") {
            return Some(stripped);
        }
        return Some(trimmed.to_string());
    }

    if lower.starts_with("//./pipe/") || lower.starts_with(r"\\.\pipe\") {
        return Some(trimmed.replace('\\', "/"));
    }

    for (prefix, normalized_scheme) in [("http://", "http://"), ("tcp://", "http://")] {
        if lower.starts_with(prefix) {
            let rest = &trimmed[prefix.len()..];
            let host_port = rest.split('/').next().unwrap_or("");
            let lower_host_port = host_port.to_ascii_lowercase();
            let valid_loopback = lower_host_port.starts_with("127.0.0.1:")
                || lower_host_port.starts_with("localhost:");
            if valid_loopback {
                return Some(format!("{normalized_scheme}{host_port}"));
            }
            return None;
        }
    }

    None
}

fn is_http_endpoint(endpoint: &str) -> bool {
    let lower = endpoint.trim().to_ascii_lowercase();
    lower.starts_with("http://") || lower.starts_with("tcp://")
}

/// Headless Docker Engine client backed by `bollard` over a Windows Named Pipe.
#[derive(Clone)]
pub struct DockerClient {
    docker: Docker,
    active_pipe: String,
    config: DockerClientConfig,
}

impl std::fmt::Debug for DockerClient {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("DockerClient")
            .field("active_pipe", &self.active_pipe)
            .field("timeout_secs", &self.config.timeout_secs)
            .field(
                "allow_docker_engine_alias",
                &self.config.allow_docker_engine_alias,
            )
            .finish_non_exhaustive()
    }
}

impl DockerClient {
    /// Connects to the default Keel Named Pipe (`//./pipe/keel_docker_engine` or `KEEL_DOCKER_PIPE`).
    pub fn connect_default() -> KeelResult<Self> {
        Self::connect(DockerClientConfig::from_env())
    }

    /// Connects to the configured primary endpoint (Named Pipe or loopback HTTP) without immediately probing `_ping`.
    pub fn connect(config: DockerClientConfig) -> KeelResult<Self> {
        let endpoint = config.pipe_path.clone();
        let docker = connect_endpoint(&endpoint, config.timeout_secs)?;
        Ok(Self {
            docker,
            active_pipe: endpoint,
            config,
        })
    }

    /// Connects and verifies Engine reachability via `_ping` across local candidate endpoints
    /// (valid local `DOCKER_HOST`, `//./pipe/docker_engine`, `//./pipe/dockerDesktopLinuxEngine`,
    /// `//./pipe/keel_docker_engine`, and `http://127.0.0.1:23750`).
    pub async fn connect_and_ping(config: DockerClientConfig) -> KeelResult<Self> {
        let candidates = config.candidate_endpoints();
        let mut last_error: Option<KeelError> = None;

        for endpoint in candidates {
            match connect_endpoint(&endpoint, config.timeout_secs) {
                Ok(docker) => {
                    let client = Self {
                        docker,
                        active_pipe: endpoint.clone(),
                        config: config.clone(),
                    };
                    let probe = tokio::time::timeout(
                        Duration::from_millis(ENDPOINT_PROBE_TIMEOUT_MS),
                        client.ping_once(),
                    )
                    .await;
                    match probe {
                        Ok(Ok(_)) => return Ok(client),
                        Ok(Err(err)) => {
                            warn!(
                                endpoint = %endpoint,
                                code = %err.code,
                                "Docker endpoint ping failed"
                            );
                            last_error = Some(err);
                        }
                        Err(_) => {
                            warn!(endpoint = %endpoint, "Docker endpoint ping timed out");
                            last_error = Some(KeelError::new(
                                "ENGINE_OFFLINE",
                                format!("Docker endpoint '{endpoint}' timed out during _ping"),
                            ));
                        }
                    }
                }
                Err(err) => {
                    warn!(
                        endpoint = %endpoint,
                        code = %err.code,
                        "Failed to open Docker endpoint"
                    );
                    last_error = Some(err);
                }
            }
        }

        Err(last_error.unwrap_or_else(|| {
            KeelError::new(
                "ENGINE_OFFLINE",
                "Docker Engine is offline and no configured local endpoint responded",
            )
        }))
    }

    /// Connects directly to the given endpoint and verifies reachability with backoff.
    pub async fn connect_endpoint_and_ping(
        endpoint: impl Into<String>,
        backoff: BackoffPolicy,
    ) -> KeelResult<Self> {
        let endpoint = endpoint.into();
        let cfg = DockerClientConfig::with_pipe(endpoint).with_backoff(backoff);
        let client = Self::connect(cfg)?;
        client.ping_with_backoff().await?;
        Ok(client)
    }

    pub fn docker(&self) -> &Docker {
        &self.docker
    }

    pub fn active_pipe(&self) -> &str {
        &self.active_pipe
    }

    pub fn active_endpoint(&self) -> String {
        self.active_pipe.clone()
    }

    /// Formats the active engine endpoint as a Docker CLI-compatible `DOCKER_HOST` value.
    pub fn docker_host_env(&self) -> String {
        let trimmed = self.active_pipe.trim();
        let lower = trimmed.to_ascii_lowercase();
        if let Some(rest) = trimmed.strip_prefix("http://").or_else(|| {
            if lower.starts_with("http://") {
                Some(&trimmed[7..])
            } else {
                None
            }
        }) {
            return format!("tcp://{rest}");
        }
        if lower.starts_with("tcp://")
            || lower.starts_with("npipe://")
            || lower.starts_with("unix://")
            || lower.starts_with("https://")
        {
            return trimmed.to_string();
        }
        format!("npipe://{trimmed}")
    }

    pub fn to_engine_status(
        &self,
        connected: bool,
        wsl_distro: Option<String>,
        message: Option<String>,
    ) -> EngineStatus {
        EngineStatus {
            connected,
            active_pipe: self.active_pipe.clone(),
            endpoint: self.active_pipe.clone(),
            wsl_distro,
            message,
            state: if connected {
                EngineLifecycleState::Running
            } else {
                EngineLifecycleState::Stopped
            },
            woken_by_cli: false,
        }
    }

    pub fn config(&self) -> &DockerClientConfig {
        &self.config
    }

    /// Executes a single Docker `_ping` call.
    pub async fn ping_once(&self) -> KeelResult<String> {
        self.docker
            .ping()
            .await
            .map_err(|err| map_bollard_error("ping", err))
    }

    /// Probes Docker `_ping` with the client's configured exponential backoff policy.
    pub async fn ping_with_backoff(&self) -> KeelResult<String> {
        self.ping_with_custom_backoff(self.config.backoff).await
    }

    /// Probes Docker `_ping` using an explicit [`BackoffPolicy`].
    pub async fn ping_with_custom_backoff(&self, policy: BackoffPolicy) -> KeelResult<String> {
        let max_attempts = policy.max_attempts.max(1);
        let mut last_detail = String::new();

        for attempt in 1..=max_attempts {
            match self.ping_once().await {
                Ok(resp) => return Ok(resp),
                Err(err) => {
                    last_detail = err.detail.clone().unwrap_or_else(|| err.message.clone());
                    if attempt < max_attempts {
                        let delay = policy.delay_for_attempt(attempt);
                        warn!(
                            attempt,
                            max_attempts,
                            delay_ms = delay.as_millis() as u64,
                            pipe = %self.active_pipe,
                            "Docker _ping failed; retrying with backoff"
                        );
                        tokio::time::sleep(delay).await;
                    }
                }
            }
        }

        Err(KeelError::with_detail(
            "ENGINE_OFFLINE",
            format!(
                "Docker Engine did not respond on '{}' after {} attempt(s)",
                self.active_pipe, max_attempts
            ),
            last_detail,
        ))
    }
}

fn connect_endpoint(endpoint: &str, timeout_secs: u64) -> KeelResult<Docker> {
    let trimmed = endpoint.trim();
    if trimmed.is_empty() {
        return Err(KeelError::new(
            "INVALID_PIPE_CONFIG",
            "Docker endpoint path cannot be empty",
        ));
    }

    if is_http_endpoint(trimmed) {
        Docker::connect_with_http(trimmed, timeout_secs, API_DEFAULT_VERSION)
            .map_err(|err| map_bollard_error("connect_http", err))
    } else {
        connect_named_pipe(trimmed, timeout_secs)
    }
}

#[cfg(windows)]
fn connect_named_pipe(pipe: &str, timeout_secs: u64) -> KeelResult<Docker> {
    Docker::connect_with_named_pipe(pipe, timeout_secs, API_DEFAULT_VERSION)
        .map_err(|err| map_bollard_error("connect_named_pipe", err))
}

/// Keel ships for Windows only; this keeps the crate buildable for the database tests on Linux CI.
#[cfg(not(windows))]
fn connect_named_pipe(pipe: &str, _timeout_secs: u64) -> KeelResult<Docker> {
    Err(KeelError::new(
        "INVALID_PIPE_CONFIG",
        format!("Named Pipe '{pipe}' is only available on Windows"),
    ))
}

/// Returns true if a `bollard` error represents an offline engine, missing Named Pipe,
/// or transport-level disconnect.
pub fn is_offline_error(err: &BollardError) -> bool {
    match err {
        BollardError::IOError { .. }
        | BollardError::SocketNotFoundError(_)
        | BollardError::RequestTimeoutError
        | BollardError::HyperResponseError { .. } => true,
        BollardError::DockerResponseServerError { .. } => false,
        other => {
            let lowered = other.to_string().to_ascii_lowercase();
            lowered.contains("cannot find the file specified")
                || lowered.contains("os error 2")
                || lowered.contains("os error 231")
                || lowered.contains("os error 232")
                || lowered.contains("broken pipe")
                || lowered.contains("connection refused")
                || lowered.contains("named pipe")
                || lowered.contains("channel closed")
        }
    }
}

/// Maps any `bollard::errors::Error` into a structured, non-panicking [`KeelError`].
pub fn map_bollard_error(operation: &str, err: BollardError) -> KeelError {
    if is_offline_error(&err) {
        return KeelError::with_detail(
            "ENGINE_OFFLINE",
            format!("Docker Engine is offline or Named Pipe is unavailable during '{operation}'"),
            err.to_string(),
        );
    }

    match err {
        BollardError::DockerResponseServerError {
            status_code: 404,
            message,
        } => KeelError::with_detail(
            "NOT_FOUND",
            format!("Docker resource not found during '{operation}'"),
            message,
        ),
        BollardError::DockerResponseServerError {
            status_code: 409,
            message,
        } => KeelError::with_detail(
            "CONFLICT",
            format!("Docker conflict during '{operation}'"),
            message,
        ),
        BollardError::DockerResponseServerError {
            status_code: 400,
            message,
        } => KeelError::with_detail(
            "INVALID_REQUEST",
            format!("Invalid Docker request during '{operation}'"),
            message,
        ),
        BollardError::DockerResponseServerError {
            status_code: 304,
            message,
        } => KeelError::with_detail(
            "NOT_MODIFIED",
            format!("Docker resource already in desired state during '{operation}'"),
            message,
        ),
        other => KeelError::with_detail(
            "DOCKER_ERROR",
            format!("Docker operation '{operation}' failed"),
            other.to_string(),
        ),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn default_config_targets_keel_named_pipe_exclusively() {
        let cfg = DockerClientConfig::default();
        assert_eq!(cfg.pipe_path, "//./pipe/keel_docker_engine");
        assert!(!cfg.allow_docker_engine_alias);
        assert_eq!(cfg.candidate_pipes(), vec!["//./pipe/keel_docker_engine"]);
    }

    #[test]
    fn alias_config_appends_docker_engine_pipe_fallback() {
        let cfg = DockerClientConfig::default().with_docker_engine_alias(true);
        assert_eq!(
            cfg.candidate_pipes(),
            vec!["//./pipe/keel_docker_engine", "//./pipe/docker_engine"]
        );
    }

    #[test]
    fn backoff_policy_grows_exponentially_and_caps() {
        let policy = BackoffPolicy::new(5, 100, 500);
        assert_eq!(policy.delay_for_attempt(1), Duration::from_millis(100));
        assert_eq!(policy.delay_for_attempt(2), Duration::from_millis(200));
        assert_eq!(policy.delay_for_attempt(3), Duration::from_millis(400));
        assert_eq!(policy.delay_for_attempt(4), Duration::from_millis(500));
        assert_eq!(policy.delay_for_attempt(20), Duration::from_millis(500));
    }

    #[test]
    fn offline_io_error_maps_to_engine_offline_keel_error() {
        let io_err = std::io::Error::new(
            std::io::ErrorKind::NotFound,
            "The system cannot find the file specified. (os error 2)",
        );
        let err = map_bollard_error("ping", BollardError::IOError { err: io_err });
        assert_eq!(err.code, "ENGINE_OFFLINE");
    }

    #[tokio::test]
    async fn ping_with_backoff_returns_engine_offline_for_missing_pipe() {
        let cfg = DockerClientConfig::with_pipe("//./pipe/keel_nonexistent_test_pipe_99999")
            .with_backoff(BackoffPolicy::new(2, 5, 10));
        let client_result = DockerClient::connect(cfg);
        match client_result {
            Ok(client) => {
                let err = client.ping_with_backoff().await;
                assert!(matches!(err, Err(KeelError { ref code, .. }) if code == "ENGINE_OFFLINE"));
            }
            Err(err) => {
                assert_eq!(err.code, "ENGINE_OFFLINE");
            }
        }
    }

    #[test]
    fn ssh_docker_host_is_ignored_and_loopback_bridge_included() {
        let cfg = DockerClientConfig::default();
        let candidates =
            cfg.candidate_endpoints_with_docker_host(Some("ssh://ubuntu@prod-host.example.com"));
        assert!(!candidates.iter().any(|c| c.starts_with("ssh://")));
        assert_eq!(
            candidates,
            vec![
                "//./pipe/docker_engine",
                "//./pipe/dockerDesktopLinuxEngine",
                "//./pipe/keel_docker_engine",
                "http://127.0.0.1:23750",
            ]
        );
    }

    #[test]
    fn remote_tcp_docker_host_is_ignored_while_local_tcp_is_accepted_first() {
        let cfg = DockerClientConfig::default();

        let remote_candidates =
            cfg.candidate_endpoints_with_docker_host(Some("tcp://192.168.1.50:2375"));
        assert!(!remote_candidates.iter().any(|c| c.contains("192.168.1.50")));

        let local_candidates =
            cfg.candidate_endpoints_with_docker_host(Some("tcp://127.0.0.1:23755"));
        assert_eq!(local_candidates[0], "http://127.0.0.1:23755");
        assert!(local_candidates.contains(&"http://127.0.0.1:23750".to_string()));
    }

    #[test]
    fn connect_accepts_loopback_http_endpoint_and_reports_active_endpoint() {
        let cfg = DockerClientConfig::with_pipe(WSL_BRIDGE_URL);
        let client = DockerClient::connect(cfg).expect("connect_with_http client");
        assert_eq!(client.active_endpoint(), "http://127.0.0.1:23750");
        assert_eq!(client.active_pipe(), "http://127.0.0.1:23750");
        assert_eq!(client.docker_host_env(), "tcp://127.0.0.1:23750");
    }

    #[test]
    fn docker_host_env_handles_named_pipes_http_and_tcp_schemes() {
        let pipe_client =
            DockerClient::connect(DockerClientConfig::with_pipe("//./pipe/keel_docker_engine"))
                .expect("named pipe client");
        assert_eq!(
            pipe_client.docker_host_env(),
            "npipe:////./pipe/keel_docker_engine"
        );

        let tcp_client =
            DockerClient::connect(DockerClientConfig::with_pipe("tcp://127.0.0.1:23755"))
                .expect("tcp client");
        assert_eq!(tcp_client.docker_host_env(), "tcp://127.0.0.1:23755");
    }

    #[test]
    fn keel_isolated_mode_never_returns_docker_desktop_pipes_or_docker_host() {
        let cfg = DockerClientConfig::default()
            .with_engine_mode(EngineMode::KeelIsolated)
            .with_docker_engine_alias(true);

        assert_eq!(cfg.candidate_pipes(), vec!["//./pipe/keel_docker_engine"]);

        for docker_host in [
            None,
            Some("npipe:////./pipe/docker_engine"),
            Some("npipe:////./pipe/dockerDesktopLinuxEngine"),
            Some("tcp://127.0.0.1:2375"),
            Some("http://localhost:2375"),
        ] {
            let endpoints = cfg.candidate_endpoints_with_docker_host(docker_host);
            assert_eq!(endpoints, vec!["//./pipe/keel_docker_engine"]);
            assert!(!endpoints.iter().any(|e| is_docker_desktop_endpoint(e)));
        }

        // Even if KEEL_DOCKER_PIPE was accidentally pointed to Docker Desktop's pipe,
        // KeelIsolated refuses to probe it.
        let contaminated = DockerClientConfig::with_pipe(DOCKER_ENGINE_ALIAS_PIPE)
            .with_engine_mode(EngineMode::KeelIsolated);
        assert_eq!(
            contaminated.candidate_endpoints_with_docker_host(Some(DOCKER_DESKTOP_LINUX_PIPE)),
            vec!["//./pipe/keel_docker_engine"]
        );
    }

    #[test]
    fn candidate_endpoints_use_active_ephemeral_bridge_url_when_present() {
        let auto_cfg = DockerClientConfig::default();
        let auto_endpoints =
            auto_cfg.candidate_endpoints_with_options(None, Some("http://127.0.0.1:54321"));
        assert_eq!(
            auto_endpoints.last().map(String::as_str),
            Some("http://127.0.0.1:54321")
        );
        assert!(!auto_endpoints.contains(&WSL_BRIDGE_URL.to_string()));

        let isolated_cfg = DockerClientConfig::default().with_engine_mode(EngineMode::KeelIsolated);
        assert_eq!(
            isolated_cfg.candidate_endpoints_with_options(None, Some("http://127.0.0.1:54321")),
            vec!["//./pipe/keel_docker_engine", "http://127.0.0.1:54321"]
        );
    }
}
