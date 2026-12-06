use crate::contracts::{KeelError, KeelResult};
use crate::wsl::CREATE_NO_WINDOW;
use std::future::Future;
use std::pin::Pin;
use std::process::Stdio;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio::process::{Child, Command};
use tokio_util::sync::CancellationToken;
use tracing::{debug, info, warn};

const WSL_TERMINATE_TIMEOUT: Duration = Duration::from_secs(10);

/// Handle to a running keepalive child process.
pub trait KeepaliveChild: Send + 'static {
    fn terminate(&mut self);
    fn wait<'a>(&'a mut self) -> Pin<Box<dyn Future<Output = std::io::Result<()>> + Send + 'a>>;
}

/// Spawns a foreground keepalive child for a WSL2 distro (mockable for unit tests).
pub trait KeepaliveSpawner: Send + Sync + 'static {
    fn spawn(&self, distro: &str) -> KeelResult<Box<dyn KeepaliveChild>>;
}

struct TokioWslKeepaliveChild {
    child: Child,
}

impl KeepaliveChild for TokioWslKeepaliveChild {
    fn terminate(&mut self) {
        let _ = self.child.start_kill();
    }

    fn wait<'a>(&'a mut self) -> Pin<Box<dyn Future<Output = std::io::Result<()>> + Send + 'a>> {
        Box::pin(async move {
            let _status = self.child.wait().await?;
            Ok(())
        })
    }
}

/// Production spawner running `wsl.exe -d <distro> -u root -- sh -c "exec sleep infinity"`
/// with `CREATE_NO_WINDOW` and `kill_on_drop(true)`.
#[derive(Debug, Default)]
pub struct WslKeepaliveSpawner;

impl KeepaliveSpawner for WslKeepaliveSpawner {
    fn spawn(&self, distro: &str) -> KeelResult<Box<dyn KeepaliveChild>> {
        let mut cmd = Command::new("wsl.exe");
        cmd.args([
            "-d",
            distro,
            "-u",
            "root",
            "--",
            "sh",
            "-c",
            "exec sleep infinity",
        ])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .kill_on_drop(true);

        #[cfg(windows)]
        cmd.creation_flags(CREATE_NO_WINDOW);

        let child = cmd.spawn().map_err(|err| {
            KeelError::with_detail(
                "WSL_KEEPALIVE_SPAWN_FAILED",
                format!("Failed to start WSL2 keepalive session for '{distro}'"),
                err.to_string(),
            )
        })?;

        Ok(Box::new(TokioWslKeepaliveChild { child }))
    }
}

struct ActiveKeepalive {
    id: u64,
    distro: String,
    cancel: CancellationToken,
}

/// Maintains at most one lightweight foreground keepalive session per active WSL2 distro
/// so WSL2 does not auto-terminate `keel-wsl` after ~8 seconds of inactivity.
pub struct WslKeepaliveSupervisor {
    spawner: Arc<dyn KeepaliveSpawner>,
    active: Arc<Mutex<Option<ActiveKeepalive>>>,
    next_id: AtomicU64,
}

impl Default for WslKeepaliveSupervisor {
    fn default() -> Self {
        Self::new()
    }
}

impl WslKeepaliveSupervisor {
    pub fn new() -> Self {
        Self::with_spawner(Arc::new(WslKeepaliveSpawner))
    }

    pub fn with_spawner(spawner: Arc<dyn KeepaliveSpawner>) -> Self {
        Self {
            spawner,
            active: Arc::new(Mutex::new(None)),
            next_id: AtomicU64::new(1),
        }
    }

    /// Starts the keepalive session for `distro` idempotently.
    /// Returns `Ok(true)` if a new keepalive child was spawned, or `Ok(false)` if already active for `distro`.
    pub fn start(&self, distro: &str) -> KeelResult<bool> {
        if distro.chars().any(char::is_control) {
            return Err(KeelError::new("INVALID_INPUT", "Invalid WSL2 distro name"));
        }
        let trimmed = distro.trim();
        if trimmed.is_empty() {
            return Err(KeelError::new("INVALID_INPUT", "Invalid WSL2 distro name"));
        }

        let previous = {
            let mut guard = self.active.lock().map_err(|_| {
                KeelError::new(
                    "WSL_SUPERVISOR_LOCK_FAILED",
                    "WSL2 keepalive supervisor lock poisoned",
                )
            })?;
            if let Some(existing) = guard.as_ref() {
                if existing.distro.eq_ignore_ascii_case(trimmed) && !existing.cancel.is_cancelled()
                {
                    return Ok(false);
                }
            }
            guard.take()
        };

        if let Some(prev) = previous {
            prev.cancel.cancel();
        }

        let mut child = self.spawner.spawn(trimmed)?;
        let cancel = CancellationToken::new();
        let child_token = cancel.clone();
        let session_id = self.next_id.fetch_add(1, Ordering::Relaxed);
        let distro_label = trimmed.to_string();

        {
            let mut guard = self.active.lock().map_err(|_| {
                cancel.cancel();
                child.terminate();
                KeelError::new(
                    "WSL_SUPERVISOR_LOCK_FAILED",
                    "WSL2 keepalive supervisor lock poisoned",
                )
            })?;
            *guard = Some(ActiveKeepalive {
                id: session_id,
                distro: trimmed.to_string(),
                cancel,
            });
        }

        let active_ref = Arc::clone(&self.active);
        tokio::spawn(async move {
            tokio::select! {
                () = child_token.cancelled() => {
                    debug!(distro = %distro_label, "Stopping WSL2 keepalive supervisor child");
                    child.terminate();
                }
                wait_res = child.wait() => {
                    match wait_res {
                        Ok(()) => {
                            warn!(distro = %distro_label, "WSL2 keepalive child exited prematurely; clearing active state");
                        }
                        Err(err) => {
                            warn!(distro = %distro_label, error = %err, "WSL2 keepalive child wait failed; clearing active state");
                        }
                    }
                    if let Ok(mut guard) = active_ref.lock() {
                        if guard.as_ref().is_some_and(|a| a.id == session_id) {
                            guard.take();
                        }
                    }
                    child_token.cancel();
                }
            }
            drop(child);
        });

        info!(distro = %trimmed, "Started WSL2 keepalive supervisor");
        Ok(true)
    }

    /// Cancels the active keepalive session cleanly without blocking.
    /// Returns the distro name that was active, if any.
    pub fn stop(&self) -> Option<String> {
        let prev = match self.active.lock() {
            Ok(mut guard) => guard.take(),
            Err(_) => None,
        };
        if let Some(active) = prev {
            active.cancel.cancel();
            Some(active.distro)
        } else {
            None
        }
    }

    /// Cancels the keepalive child and issues `wsl.exe --terminate <distro>` asynchronously with a timeout.
    pub async fn stop_and_terminate(&self, fallback_distro: Option<&str>) {
        let stopped_distro = self.stop();
        let target = stopped_distro
            .as_deref()
            .or(fallback_distro)
            .map(str::trim)
            .filter(|s| !s.is_empty());

        let Some(distro) = target else {
            return;
        };

        let mut cmd = Command::new("wsl.exe");
        cmd.args(["--terminate", distro])
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .kill_on_drop(true);
        #[cfg(windows)]
        cmd.creation_flags(CREATE_NO_WINDOW);

        match tokio::time::timeout(WSL_TERMINATE_TIMEOUT, cmd.status()).await {
            Ok(Ok(status)) => {
                debug!(distro = %distro, success = status.success(), "Terminated WSL2 distro");
            }
            Ok(Err(err)) => {
                warn!(distro = %distro, error = %err, "Failed running wsl.exe --terminate");
            }
            Err(_) => {
                warn!(distro = %distro, "Timed out waiting for wsl.exe --terminate");
            }
        }
    }

    /// Returns whether a keepalive session is currently active.
    pub fn is_running(&self) -> bool {
        self.active
            .lock()
            .ok()
            .and_then(|g| g.as_ref().map(|a| !a.cancel.is_cancelled()))
            .unwrap_or(false)
    }

    /// Returns the name of the distro currently held alive, if any.
    pub fn active_distro(&self) -> Option<String> {
        self.active.lock().ok().and_then(|g| {
            g.as_ref()
                .filter(|a| !a.cancel.is_cancelled())
                .map(|a| a.distro.clone())
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use tokio::sync::oneshot;

    struct MockChild {
        terminated: Arc<AtomicUsize>,
        exit_rx: Option<oneshot::Receiver<()>>,
    }

    impl KeepaliveChild for MockChild {
        fn terminate(&mut self) {
            self.terminated.fetch_add(1, Ordering::SeqCst);
        }

        fn wait<'a>(
            &'a mut self,
        ) -> Pin<Box<dyn Future<Output = std::io::Result<()>> + Send + 'a>> {
            Box::pin(async move {
                if let Some(rx) = self.exit_rx.take() {
                    let _ = rx.await;
                    Ok(())
                } else {
                    std::future::pending().await
                }
            })
        }
    }

    struct MockSpawner {
        spawn_count: Arc<AtomicUsize>,
        terminated_count: Arc<AtomicUsize>,
        pending_exits: Mutex<Vec<oneshot::Sender<()>>>,
        use_exit_channels: bool,
    }

    impl MockSpawner {
        fn new() -> Self {
            Self {
                spawn_count: Arc::new(AtomicUsize::new(0)),
                terminated_count: Arc::new(AtomicUsize::new(0)),
                pending_exits: Mutex::new(Vec::new()),
                use_exit_channels: false,
            }
        }

        fn with_controllable_exit() -> Self {
            Self {
                use_exit_channels: true,
                ..Self::new()
            }
        }

        fn trigger_next_exit(&self) {
            if let Ok(mut guard) = self.pending_exits.lock() {
                if !guard.is_empty() {
                    let tx = guard.remove(0);
                    let _ = tx.send(());
                }
            }
        }
    }

    impl KeepaliveSpawner for MockSpawner {
        fn spawn(&self, _distro: &str) -> KeelResult<Box<dyn KeepaliveChild>> {
            self.spawn_count.fetch_add(1, Ordering::SeqCst);
            let exit_rx = if self.use_exit_channels {
                let (tx, rx) = oneshot::channel();
                if let Ok(mut guard) = self.pending_exits.lock() {
                    guard.push(tx);
                }
                Some(rx)
            } else {
                None
            };
            Ok(Box::new(MockChild {
                terminated: self.terminated_count.clone(),
                exit_rx,
            }))
        }
    }

    #[tokio::test]
    async fn start_is_idempotent_and_stop_cancels_cleanly() {
        let spawner = Arc::new(MockSpawner::new());
        let supervisor = WslKeepaliveSupervisor::with_spawner(spawner.clone());

        assert!(!supervisor.is_running());
        assert_eq!(supervisor.active_distro(), None);

        let first = supervisor.start("keel-wsl").expect("first start");
        assert!(first);
        assert!(supervisor.is_running());
        assert_eq!(supervisor.active_distro().as_deref(), Some("keel-wsl"));
        assert_eq!(spawner.spawn_count.load(Ordering::SeqCst), 1);

        // Calling start again for the same distro must NOT spawn a duplicate keepalive child
        let second = supervisor.start("keel-wsl").expect("second start");
        assert!(!second);
        assert_eq!(spawner.spawn_count.load(Ordering::SeqCst), 1);

        // Stopping cancels the CancellationToken and terminates the child
        let stopped = supervisor.stop();
        assert_eq!(stopped.as_deref(), Some("keel-wsl"));
        assert!(!supervisor.is_running());

        tokio::time::sleep(Duration::from_millis(20)).await;
        assert_eq!(spawner.terminated_count.load(Ordering::SeqCst), 1);
    }

    #[tokio::test]
    async fn switching_distro_terminates_previous_keepalive() {
        let spawner = Arc::new(MockSpawner::new());
        let supervisor = WslKeepaliveSupervisor::with_spawner(spawner.clone());

        assert!(supervisor.start("keel-wsl").expect("start keel-wsl"));
        assert!(supervisor.start("Ubuntu").expect("switch to Ubuntu"));
        assert_eq!(spawner.spawn_count.load(Ordering::SeqCst), 2);
        assert_eq!(supervisor.active_distro().as_deref(), Some("Ubuntu"));

        tokio::time::sleep(Duration::from_millis(20)).await;
        assert_eq!(spawner.terminated_count.load(Ordering::SeqCst), 1);

        supervisor.stop();
        tokio::time::sleep(Duration::from_millis(20)).await;
        assert_eq!(spawner.terminated_count.load(Ordering::SeqCst), 2);
    }

    #[test]
    fn start_rejects_empty_or_control_char_distro_names() {
        let spawner = Arc::new(MockSpawner::new());
        let supervisor = WslKeepaliveSupervisor::with_spawner(spawner);

        assert_eq!(
            supervisor.start("   ").expect_err("empty").code,
            "INVALID_INPUT"
        );
        assert_eq!(
            supervisor.start("keel-wsl\n").expect_err("newline").code,
            "INVALID_INPUT"
        );
    }

    #[tokio::test]
    async fn premature_child_exit_clears_active_state_and_allows_respawn() {
        let spawner = Arc::new(MockSpawner::with_controllable_exit());
        let supervisor = WslKeepaliveSupervisor::with_spawner(spawner.clone());

        assert!(supervisor.start("keel-wsl").expect("initial start"));
        assert!(supervisor.is_running());
        assert_eq!(supervisor.active_distro().as_deref(), Some("keel-wsl"));

        // Simulate external `wsl --shutdown` killing the keepalive child prematurely.
        spawner.trigger_next_exit();
        tokio::time::sleep(Duration::from_millis(20)).await;

        assert!(!supervisor.is_running());
        assert_eq!(supervisor.active_distro(), None);

        // Subsequent start must respawn instead of returning false on stale state.
        assert!(supervisor.start("keel-wsl").expect("respawn after exit"));
        assert!(supervisor.is_running());
        assert_eq!(spawner.spawn_count.load(Ordering::SeqCst), 2);
        supervisor.stop();
    }
}
