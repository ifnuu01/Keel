//! Live `BuildKit` Control API client for CLI builds (`TKT-KEEL-86`).
//!
//! `docker build` / `docker compose build` / `docker buildx build` (default `docker` driver)
//! run inside the `BuildKit` instance embedded in `dockerd`. `dockerd` exposes that instance's
//! gRPC API through `POST /grpc` with `Upgrade: h2c`: after `101 Switching Protocols` the same
//! byte stream speaks HTTP/2 with prior knowledge. Over it we open:
//!
//! * `moby.buildkit.v1.Control/ListenBuildHistory` (`ActiveOnly = true`) for `STARTED` /
//!   `COMPLETE` / `DELETED` events, and
//! * one `moby.buildkit.v1.Control/Status` stream per running build for live vertices + logs.
//!
//! Everything is multiplexed on ONE Docker endpoint connection, and protobuf is decoded with
//! the hand-written wire helpers in `history_db.rs` / `status_blob.rs` (no `prost`/`protoc`).
//!
//! Idle-sleep guard (`TKT-KEEL-80`): a connection is only ever opened when a Docker client is
//! cached and the Named Pipe bridge is neither sleeping nor waking, because opening the pipe
//! while it sleeps would wake `keel-wsl` on demand. The watcher is started/stopped together
//! with the Docker `/events` bridge, which `AppState::sleep_engine` / `stop_engine` tear down
//! before the pipe is marked sleeping.

use super::history_db::{decode_buildkit_entry, next_pb_field, PbField};
use super::status_blob::StatusAccumulator;
use super::ActiveBuildsChangedEvent;
use crate::contracts::{BuildRecord, BuildStatus};
use crate::docker::client::BackoffPolicy;
use crate::docker::named_pipe_bridge::{is_named_pipe_sleeping, is_named_pipe_waking};
use crate::state::AppState;
use bytes::Bytes;
use std::collections::HashMap;
use std::time::{Duration, SystemTime, UNIX_EPOCH};
use tauri::{AppHandle, Emitter, Manager};
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};
use tokio::task::JoinHandle;
use tokio_util::sync::CancellationToken;
use tracing::{debug, warn};

/// Global event: the set of active builds changed (badge + sidebar pulse on every page).
pub const ACTIVE_BUILDS_CHANGED_EVENT: &str = "keel://active-builds-changed";
/// Throttled live steps + new log lines for one CLI build.
pub const CLI_BUILD_PROGRESS_EVENT: &str = "keel://cli-build-progress";

const LISTEN_BUILD_HISTORY_PATH: &str = "/moby.buildkit.v1.Control/ListenBuildHistory";
const STATUS_PATH: &str = "/moby.buildkit.v1.Control/Status";
const H2C_UPGRADE_REQUEST: &[u8] = b"POST /grpc HTTP/1.1\r\nHost: docker\r\nUser-Agent: keel-buildkit-watcher\r\nConnection: Upgrade\r\nUpgrade: h2c\r\nContent-Length: 0\r\n\r\n";
const GRPC_HEADER_LEN: usize = 5;
const MAX_GRPC_MESSAGE_BYTES: usize = 16 * 1024 * 1024;
const MAX_UPGRADE_HEAD_BYTES: usize = 16 * 1024;
const UPGRADE_TIMEOUT: Duration = Duration::from_secs(5);
const PROGRESS_EMIT_INTERVAL: Duration = Duration::from_millis(250);
const STATUS_FINALIZE_GRACE: Duration = Duration::from_millis(1_500);
const GRPC_STATUS_UNIMPLEMENTED: u32 = 12;
/// Reconnect backoff: 1 s, 2 s, 4 s … capped at 30 s (mirrors `docker/events.rs`).
const RECONNECT_BACKOFF: BackoffPolicy = BackoffPolicy {
    max_attempts: u32::MAX,
    initial_delay_ms: 1_000,
    max_delay_ms: 30_000,
};
/// Failure count used when `dockerd` has no `/grpc` or no `ListenBuildHistory` (max backoff).
const UNSUPPORTED_FAILURE_WEIGHT: u32 = 16;

#[derive(Debug, thiserror::Error)]
pub(super) enum GrpcError {
    #[error("transport I/O error: {0}")]
    Io(#[from] std::io::Error),
    #[error("HTTP/2 error: {0}")]
    H2(#[from] h2::Error),
    #[error("invalid HTTP request: {0}")]
    Http(#[from] http::Error),
    #[error("protocol error: {0}")]
    Protocol(String),
    #[error("endpoint unavailable: {0}")]
    Unavailable(String),
    #[error("BuildKit gRPC API not supported by this engine: {0}")]
    Unsupported(String),
    #[error("gRPC status {code}: {message}")]
    Status { code: u32, message: String },
}

// ---------------------------------------------------------------------------------------------
// gRPC wire framing + protobuf messages
// ---------------------------------------------------------------------------------------------

/// Wraps a protobuf message into a gRPC length-prefixed frame (uncompressed).
pub(super) fn encode_grpc_frame(message: &[u8]) -> Vec<u8> {
    let len = u32::try_from(message.len()).unwrap_or(u32::MAX);
    let mut out = Vec::with_capacity(GRPC_HEADER_LEN + message.len());
    out.push(0);
    out.extend_from_slice(&len.to_be_bytes());
    out.extend_from_slice(message);
    out
}

/// Re-assembles gRPC length-prefixed messages from arbitrary HTTP/2 DATA chunk boundaries.
#[derive(Default)]
pub(super) struct GrpcFrameDecoder {
    buf: Vec<u8>,
}

impl GrpcFrameDecoder {
    pub(super) fn push(&mut self, chunk: &[u8]) {
        self.buf.extend_from_slice(chunk);
    }

    pub(super) fn next_message(&mut self) -> Result<Option<Vec<u8>>, GrpcError> {
        let Some(header) = self.buf.get(..GRPC_HEADER_LEN) else {
            return Ok(None);
        };
        if header[0] != 0 {
            return Err(GrpcError::Protocol(
                "compressed gRPC messages are not supported".to_string(),
            ));
        }
        let len = usize::try_from(u32::from_be_bytes([
            header[1], header[2], header[3], header[4],
        ]))
        .unwrap_or(usize::MAX);
        if len > MAX_GRPC_MESSAGE_BYTES {
            return Err(GrpcError::Protocol(format!(
                "gRPC message of {len} bytes exceeds the {MAX_GRPC_MESSAGE_BYTES}-byte safety cap"
            )));
        }
        let end = GRPC_HEADER_LEN + len;
        let Some(message) = self.buf.get(GRPC_HEADER_LEN..end) else {
            return Ok(None);
        };
        let message = message.to_vec();
        self.buf.drain(..end);
        Ok(Some(message))
    }
}

fn pb_put_varint(mut value: u64, out: &mut Vec<u8>) {
    loop {
        let byte = (value & 0x7F) as u8;
        value >>= 7;
        if value == 0 {
            out.push(byte);
            return;
        }
        out.push(byte | 0x80);
    }
}

/// `BuildHistoryRequest { bool ActiveOnly = 1; string Ref = 2; bool EarlyExit = 3; }`
pub(super) fn encode_build_history_request(active_only: bool) -> Vec<u8> {
    let mut out = Vec::new();
    if active_only {
        out.extend_from_slice(&[0x08, 0x01]);
    }
    out
}

/// `StatusRequest { string Ref = 1; }`
pub(super) fn encode_status_request(build_ref: &str) -> Vec<u8> {
    let mut out = Vec::with_capacity(build_ref.len() + 4);
    out.push(0x0A);
    pb_put_varint(u64::try_from(build_ref.len()).unwrap_or(0), &mut out);
    out.extend_from_slice(build_ref.as_bytes());
    out
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum HistoryEventKind {
    Started,
    Complete,
    Deleted,
}

pub(super) struct HistoryEvent {
    pub kind: HistoryEventKind,
    pub build_ref: String,
    /// Decoded record (absent when the record carries no `CreatedAt`, e.g. some `DELETED`s).
    pub record: Option<BuildRecord>,
}

fn decode_record_ref(raw: &[u8]) -> Option<String> {
    let mut idx = 0;
    while let Some((fn_num, field)) = next_pb_field(raw, &mut idx) {
        if let (1, PbField::Bytes(b)) = (fn_num, field) {
            let text = String::from_utf8_lossy(b).trim().to_string();
            if !text.is_empty() {
                return Some(text);
            }
        }
    }
    None
}

/// `BuildHistoryEvent { BuildHistoryEventType type = 1; BuildHistoryRecord record = 2; }`
pub(super) fn decode_build_history_event(buf: &[u8]) -> Option<HistoryEvent> {
    let mut idx = 0;
    let mut kind_raw = 0u64;
    let mut record_raw: Option<&[u8]> = None;
    while let Some((fn_num, field)) = next_pb_field(buf, &mut idx) {
        match (fn_num, field) {
            (1, PbField::Varint(v)) => kind_raw = v,
            (2, PbField::Bytes(b)) => record_raw = Some(b),
            _ => {}
        }
    }
    let kind = match kind_raw {
        0 => HistoryEventKind::Started,
        1 => HistoryEventKind::Complete,
        2 => HistoryEventKind::Deleted,
        _ => return None,
    };
    let record_raw = record_raw?;
    let build_ref = decode_record_ref(record_raw)?;
    let record = decode_buildkit_entry(&build_ref, record_raw).map(|e| e.record);
    Some(HistoryEvent {
        kind,
        build_ref,
        record,
    })
}

/// Reads `grpc-status` / `grpc-message` from response headers or trailers.
pub(super) fn grpc_status_from_headers(headers: &http::HeaderMap) -> Option<(u32, String)> {
    let code = headers
        .get("grpc-status")?
        .to_str()
        .ok()?
        .trim()
        .parse::<u32>()
        .ok()?;
    let message = headers
        .get("grpc-message")
        .and_then(|v| v.to_str().ok())
        .unwrap_or_default()
        .to_string();
    Some((code, message))
}

fn check_grpc_status(headers: &http::HeaderMap) -> Result<(), GrpcError> {
    match grpc_status_from_headers(headers) {
        None | Some((0, _)) => Ok(()),
        Some((GRPC_STATUS_UNIMPLEMENTED, message)) => Err(GrpcError::Unsupported(message)),
        Some((code, message)) => Err(GrpcError::Status { code, message }),
    }
}

// ---------------------------------------------------------------------------------------------
// Transport: Docker endpoint -> HTTP/1.1 `POST /grpc` h2c upgrade -> HTTP/2 client
// ---------------------------------------------------------------------------------------------

trait GrpcIo: AsyncRead + AsyncWrite + Unpin + Send {}
impl<T: AsyncRead + AsyncWrite + Unpin + Send> GrpcIo for T {}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) enum GrpcEndpoint {
    /// Windows Named Pipe path in `\\.\pipe\<name>` form.
    NamedPipe(String),
    /// Loopback `host:port` of the WSL HTTP bridge fallback.
    Tcp(String),
}

/// Maps the active `DockerClient` endpoint (`//./pipe/x`, `npipe://…`, `http://127.0.0.1:p`)
/// to a raw transport for the h2c upgrade. Unknown schemes return `None` (history.db fallback).
pub(super) fn resolve_grpc_endpoint(active_pipe: &str) -> Option<GrpcEndpoint> {
    let trimmed = active_pipe.trim();
    let lower = trimmed.to_ascii_lowercase();
    for prefix in ["http://", "tcp://"] {
        if lower.starts_with(prefix) {
            let host_port = trimmed.get(prefix.len()..)?.split('/').next()?.trim();
            if host_port.is_empty() {
                return None;
            }
            return Some(GrpcEndpoint::Tcp(host_port.to_string()));
        }
    }
    let rest = if lower.starts_with("npipe://") {
        trimmed.get("npipe://".len()..)?
    } else {
        trimmed
    };
    let normalized = rest.replace('/', "\\");
    if normalized.to_ascii_lowercase().starts_with(r"\\.\pipe\") {
        Some(GrpcEndpoint::NamedPipe(normalized))
    } else {
        None
    }
}

#[cfg(windows)]
fn open_named_pipe(path: &str) -> Result<Box<dyn GrpcIo>, GrpcError> {
    let client = tokio::net::windows::named_pipe::ClientOptions::new().open(path)?;
    Ok(Box::new(client))
}

#[cfg(not(windows))]
fn open_named_pipe(path: &str) -> Result<Box<dyn GrpcIo>, GrpcError> {
    Err(GrpcError::Unavailable(format!(
        "Named Pipe '{path}' is only reachable on Windows"
    )))
}

async fn open_transport(endpoint: &GrpcEndpoint) -> Result<Box<dyn GrpcIo>, GrpcError> {
    match endpoint {
        GrpcEndpoint::Tcp(addr) => {
            let stream = tokio::net::TcpStream::connect(addr.as_str()).await?;
            stream.set_nodelay(true)?;
            Ok(Box::new(stream))
        }
        GrpcEndpoint::NamedPipe(path) => open_named_pipe(path),
    }
}

/// Validates the HTTP/1.1 status line of the `/grpc` upgrade response.
pub(super) fn parse_upgrade_status(head: &[u8]) -> Result<(), GrpcError> {
    let text = String::from_utf8_lossy(head);
    let status_line = text.lines().next().unwrap_or_default().trim().to_string();
    let mut parts = status_line.split_whitespace();
    let version = parts.next().unwrap_or_default();
    let code = parts.next().unwrap_or_default();
    if !version.starts_with("HTTP/1.") {
        return Err(GrpcError::Protocol(format!(
            "unexpected upgrade response '{status_line}'"
        )));
    }
    match code {
        "101" => Ok(()),
        "400" | "404" | "405" => Err(GrpcError::Unsupported(status_line)),
        _ => Err(GrpcError::Unavailable(status_line)),
    }
}

/// Reads the upgrade response head byte-by-byte so no HTTP/2 byte that follows `\r\n\r\n`
/// (the server SETTINGS frame) is swallowed before the h2 handshake takes over the stream.
async fn read_upgrade_head<R: AsyncRead + Unpin + ?Sized>(
    io: &mut R,
) -> Result<Vec<u8>, GrpcError> {
    let mut head = Vec::with_capacity(256);
    let mut byte = [0u8; 1];
    loop {
        if io.read(&mut byte).await? == 0 {
            return Err(GrpcError::Unavailable(
                "connection closed during /grpc upgrade".to_string(),
            ));
        }
        head.push(byte[0]);
        if head.ends_with(b"\r\n\r\n") {
            return Ok(head);
        }
        if head.len() > MAX_UPGRADE_HEAD_BYTES {
            return Err(GrpcError::Protocol(
                "/grpc upgrade response head too large".to_string(),
            ));
        }
    }
}

/// One HTTP/2 connection to `dockerd`'s `BuildKit`; dropping it closes the Docker endpoint.
pub(super) struct GrpcConnection {
    send: h2::client::SendRequest<Bytes>,
    driver: JoinHandle<()>,
}

impl Drop for GrpcConnection {
    fn drop(&mut self) {
        self.driver.abort();
    }
}

pub(super) async fn connect_buildkit_control(
    endpoint: &GrpcEndpoint,
) -> Result<GrpcConnection, GrpcError> {
    let io = open_transport(endpoint).await?;
    connect_over_io(io).await
}

/// Performs `POST /grpc` (`Upgrade: h2c`) on an already-open Docker endpoint stream and
/// hands the upgraded stream to the HTTP/2 client.
async fn connect_over_io(mut io: Box<dyn GrpcIo>) -> Result<GrpcConnection, GrpcError> {
    let upgraded = tokio::time::timeout(UPGRADE_TIMEOUT, async {
        io.write_all(H2C_UPGRADE_REQUEST).await?;
        io.flush().await?;
        let head = read_upgrade_head(&mut io).await?;
        parse_upgrade_status(&head)
    })
    .await;
    match upgraded {
        Ok(result) => result?,
        Err(_) => {
            return Err(GrpcError::Unavailable(
                "timed out waiting for /grpc upgrade".to_string(),
            ))
        }
    }

    let (send, connection) = h2::client::Builder::new()
        .initial_window_size(1 << 20)
        .initial_connection_window_size(4 << 20)
        .handshake::<_, Bytes>(io)
        .await?;
    let driver = tokio::spawn(async move {
        if let Err(err) = connection.await {
            debug!(error = %err, "BuildKit h2c connection closed");
        }
    });
    Ok(GrpcConnection { send, driver })
}

/// A server-streaming gRPC call (`ListenBuildHistory`, `Status`).
pub(super) struct GrpcServerStream {
    body: h2::RecvStream,
    decoder: GrpcFrameDecoder,
    finished: bool,
}

pub(super) async fn open_server_stream(
    send: &h2::client::SendRequest<Bytes>,
    path: &str,
    request: &[u8],
) -> Result<GrpcServerStream, GrpcError> {
    let mut sender = send.clone().ready().await?;
    let req = http::Request::builder()
        .method(http::Method::POST)
        .uri(format!("http://docker{path}"))
        .header(http::header::CONTENT_TYPE, "application/grpc")
        .header(http::header::TE, "trailers")
        .body(())?;
    let (response, mut body_tx) = sender.send_request(req, false)?;
    body_tx.send_data(Bytes::from(encode_grpc_frame(request)), true)?;
    let response = response.await?;
    let (parts, body) = response.into_parts();
    if parts.status != http::StatusCode::OK {
        return Err(GrpcError::Unavailable(format!(
            "{path} answered HTTP {}",
            parts.status
        )));
    }
    // Trailers-only responses (e.g. `Unimplemented`) put `grpc-status` in the headers.
    check_grpc_status(&parts.headers)?;
    Ok(GrpcServerStream {
        body,
        decoder: GrpcFrameDecoder::default(),
        finished: false,
    })
}

impl GrpcServerStream {
    /// Next protobuf message; `Ok(None)` at a clean end of stream. Cancel-safe for `select!`.
    pub(super) async fn next_message(&mut self) -> Result<Option<Vec<u8>>, GrpcError> {
        loop {
            if let Some(message) = self.decoder.next_message()? {
                return Ok(Some(message));
            }
            if self.finished {
                return Ok(None);
            }
            if let Some(chunk) = self.body.data().await {
                let chunk = chunk?;
                let _ = self.body.flow_control().release_capacity(chunk.len());
                self.decoder.push(&chunk);
            } else {
                self.finished = true;
                if let Some(trailers) = self.body.trailers().await? {
                    check_grpc_status(&trailers)?;
                }
            }
        }
    }
}

// ---------------------------------------------------------------------------------------------
// Watcher lifecycle
// ---------------------------------------------------------------------------------------------

/// Inputs of the connect guard, sampled right before every (re)connect.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub(super) struct ConnectGate {
    pub cancelled: bool,
    pub has_client: bool,
    pub pipe_sleeping: bool,
    pub pipe_waking: bool,
}

impl ConnectGate {
    /// May the watcher open (or re-open) a connection to the Docker endpoint now?
    ///
    /// Never while the Named Pipe sleeps or wakes: a new pipe client would trigger the
    /// `TKT-KEEL-80` wake-on-demand path and boot `keel-wsl` just to watch for builds.
    pub(super) fn allows_connect(self) -> bool {
        !self.cancelled && self.has_client && !self.pipe_sleeping && !self.pipe_waking
    }
}

/// Next backoff failure count after a session ends.
pub(super) fn next_failure_count(previous: u32, outcome: SessionOutcome) -> u32 {
    match outcome {
        SessionOutcome::Cancelled => previous,
        SessionOutcome::Ended {
            received_events: true,
        } => 0,
        SessionOutcome::Ended {
            received_events: false,
        }
        | SessionOutcome::Failed => previous.saturating_add(1),
        SessionOutcome::Unsupported => previous.max(UNSUPPORTED_FAILURE_WEIGHT),
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum SessionOutcome {
    Cancelled,
    Ended { received_events: bool },
    Failed,
    Unsupported,
}

fn outcome_for_error(err: &GrpcError) -> SessionOutcome {
    match err {
        GrpcError::Unsupported(_) => SessionOutcome::Unsupported,
        _ => SessionOutcome::Failed,
    }
}

fn now_secs() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| i64::try_from(d.as_secs()).unwrap_or(0))
}

/// Emits [`ACTIVE_BUILDS_CHANGED_EVENT`] with the current live count + stream state.
pub fn emit_active_builds_changed(
    app: &AppHandle,
    reason: &str,
    build_id: Option<String>,
    source: Option<&str>,
    record: Option<BuildRecord>,
) {
    let state = app.state::<AppState>();
    let payload = ActiveBuildsChangedEvent {
        reason: reason.to_string(),
        build_id,
        source: source.map(str::to_string),
        active_count: state.active_build_total(),
        stream_connected: state.is_buildkit_stream_connected(),
        record,
    };
    if let Err(err) = app.emit(ACTIVE_BUILDS_CHANGED_EVENT, &payload) {
        debug!(error = %err, "Failed emitting active-builds-changed");
    }
}

/// Starts the `BuildKit` history watcher for the Docker endpoint `active_pipe`.
///
/// The task ends when `cancel` fires, when the engine has no client, or when the Named Pipe
/// is sleeping/waking; `AppState::start_docker_event_bridge` restarts it after a wake.
pub fn spawn_buildkit_history_watcher(
    app: AppHandle,
    active_pipe: String,
    generation: u64,
    cancel: CancellationToken,
) {
    tauri::async_runtime::spawn(async move {
        run_watcher(app, active_pipe, generation, cancel).await;
    });
}

async fn run_watcher(
    app: AppHandle,
    active_pipe: String,
    generation: u64,
    cancel: CancellationToken,
) {
    let Some(endpoint) = resolve_grpc_endpoint(&active_pipe) else {
        debug!(endpoint = %active_pipe, "No raw transport for BuildKit /grpc; using history.db fallback");
        return;
    };
    let mut failures: u32 = 0;
    loop {
        let has_client = app.state::<AppState>().docker_client.read().await.is_some();
        let gate = ConnectGate {
            cancelled: cancel.is_cancelled(),
            has_client,
            pipe_sleeping: is_named_pipe_sleeping(),
            pipe_waking: is_named_pipe_waking(),
        };
        if !gate.allows_connect() {
            break;
        }

        let outcome = run_history_session(&app, &endpoint, generation, &cancel).await;
        reset_live_state(&app, generation);
        if cancel.is_cancelled() || outcome == SessionOutcome::Cancelled {
            break;
        }
        failures = next_failure_count(failures, outcome);
        let delay = RECONNECT_BACKOFF.delay_for_attempt(failures.max(1));
        debug!(
            ?outcome,
            failures,
            delay_ms = delay.as_millis() as u64,
            "BuildKit history stream ended; backing off"
        );
        tokio::select! {
            () = cancel.cancelled() => break,
            () = tokio::time::sleep(delay) => {}
        }
    }
    reset_live_state(&app, generation);
}

fn reset_live_state(app: &AppHandle, generation: u64) {
    let state = app.state::<AppState>();
    if !state.is_current_buildkit_watcher(generation) {
        return;
    }
    let was_connected = state.set_buildkit_stream_connected(false);
    let removed = state.clear_live_cli_builds();
    if was_connected || removed > 0 {
        emit_active_builds_changed(app, "disconnected", None, None, None);
    }
}

struct StatusTaskHandle {
    cancel: CancellationToken,
    join: JoinHandle<()>,
}

async fn run_history_session(
    app: &AppHandle,
    endpoint: &GrpcEndpoint,
    generation: u64,
    cancel: &CancellationToken,
) -> SessionOutcome {
    let connection = tokio::select! {
        () = cancel.cancelled() => return SessionOutcome::Cancelled,
        res = connect_buildkit_control(endpoint) => match res {
            Ok(conn) => conn,
            Err(err) => {
                debug!(error = %err, "BuildKit /grpc connect failed; history.db fallback stays active");
                return outcome_for_error(&err);
            }
        }
    };
    let history_request = encode_build_history_request(true);
    let mut stream = tokio::select! {
        () = cancel.cancelled() => return SessionOutcome::Cancelled,
        res = open_server_stream(&connection.send, LISTEN_BUILD_HISTORY_PATH, &history_request) => match res {
            Ok(stream) => stream,
            Err(err) => {
                warn!(error = %err, "BuildKit ListenBuildHistory unavailable; history.db fallback stays active");
                return outcome_for_error(&err);
            }
        }
    };

    {
        let state = app.state::<AppState>();
        if cancel.is_cancelled() || !state.is_current_buildkit_watcher(generation) {
            return SessionOutcome::Cancelled;
        }
        state.set_buildkit_stream_connected(true);
    }
    emit_active_builds_changed(app, "connected", None, None, None);

    let session = cancel.child_token();
    let mut status_tasks: HashMap<String, StatusTaskHandle> = HashMap::new();
    let mut received_events = false;
    let outcome = loop {
        tokio::select! {
            () = cancel.cancelled() => break SessionOutcome::Cancelled,
            msg = stream.next_message() => match msg {
                Ok(Some(raw)) => {
                    received_events = true;
                    if let Some(event) = decode_build_history_event(&raw) {
                        handle_history_event(app, &connection, &session, &mut status_tasks, event);
                    }
                }
                Ok(None) => break SessionOutcome::Ended { received_events },
                Err(err) => {
                    debug!(error = %err, "BuildKit ListenBuildHistory stream error");
                    break match outcome_for_error(&err) {
                        SessionOutcome::Unsupported => SessionOutcome::Unsupported,
                        _ => SessionOutcome::Ended { received_events },
                    };
                }
            }
        }
    };

    session.cancel();
    for (_, handle) in status_tasks.drain() {
        let _ = handle.join.await;
    }
    outcome
}

fn handle_history_event(
    app: &AppHandle,
    connection: &GrpcConnection,
    session: &CancellationToken,
    status_tasks: &mut HashMap<String, StatusTaskHandle>,
    event: HistoryEvent,
) {
    let state = app.state::<AppState>();
    let build_id = event.build_ref;
    match event.kind {
        HistoryEventKind::Started => {
            let Some(record) = event.record else {
                return;
            };
            if record.status != BuildStatus::Running {
                let handle = status_tasks.remove(&build_id);
                tokio::spawn(finalize_cli_build(
                    app.clone(),
                    build_id,
                    Some(record),
                    handle,
                ));
                return;
            }
            if status_tasks.contains_key(&build_id) || !state.register_live_cli_build(record) {
                return;
            }
            let token = session.child_token();
            let join = tokio::spawn(run_status_subscription(
                app.clone(),
                connection.send.clone(),
                build_id.clone(),
                token.clone(),
            ));
            status_tasks.insert(
                build_id.clone(),
                StatusTaskHandle {
                    cancel: token,
                    join,
                },
            );
            emit_active_builds_changed(app, "started", Some(build_id), Some("cli"), None);
        }
        HistoryEventKind::Complete => {
            let handle = status_tasks.remove(&build_id);
            tokio::spawn(finalize_cli_build(
                app.clone(),
                build_id,
                event.record,
                handle,
            ));
        }
        HistoryEventKind::Deleted => {
            if let Some(handle) = status_tasks.remove(&build_id) {
                handle.cancel.cancel();
            }
            if state.remove_live_cli_build(&build_id) {
                emit_active_builds_changed(app, "deleted", Some(build_id), Some("cli"), None);
            }
        }
    }
}

/// Lets the `Status` stream drain its last lines (bounded grace), then moves the build from
/// Active into the recent-completed cache that History reads.
async fn finalize_cli_build(
    app: AppHandle,
    build_id: String,
    completed: Option<BuildRecord>,
    handle: Option<StatusTaskHandle>,
) {
    if let Some(StatusTaskHandle { cancel, mut join }) = handle {
        if tokio::time::timeout(STATUS_FINALIZE_GRACE, &mut join)
            .await
            .is_err()
        {
            cancel.cancel();
            let _ = join.await;
        }
    }
    let state = app.state::<AppState>();
    if let Some(record) = state.complete_live_cli_build(&build_id, completed) {
        emit_active_builds_changed(&app, "completed", Some(build_id), Some("cli"), Some(record));
    }
}

async fn run_status_subscription(
    app: AppHandle,
    send: h2::client::SendRequest<Bytes>,
    build_id: String,
    cancel: CancellationToken,
) {
    let mut acc = StatusAccumulator::default();
    let mut emitted_lines: u64 = 0;
    let status_request = encode_status_request(&build_id);
    let opened = tokio::select! {
        () = cancel.cancelled() => None,
        res = open_server_stream(&send, STATUS_PATH, &status_request) => match res {
            Ok(stream) => Some(stream),
            Err(err) => {
                debug!(build_id = %build_id, error = %err, "BuildKit Status stream unavailable");
                None
            }
        }
    };

    if let Some(mut stream) = opened {
        let mut ticker = tokio::time::interval(PROGRESS_EMIT_INTERVAL);
        ticker.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
        let mut dirty = false;
        loop {
            tokio::select! {
                () = cancel.cancelled() => break,
                _ = ticker.tick() => {
                    if dirty {
                        publish_status(&app, &build_id, &acc, &mut emitted_lines);
                        dirty = false;
                    }
                }
                msg = stream.next_message() => match msg {
                    Ok(Some(raw)) => {
                        acc.apply_status_response(&raw);
                        dirty = true;
                    }
                    Ok(None) => break,
                    Err(err) => {
                        debug!(build_id = %build_id, error = %err, "BuildKit Status stream closed");
                        break;
                    }
                }
            }
        }
    }

    acc.flush_pending();
    publish_status(&app, &build_id, &acc, &mut emitted_lines);
}

fn publish_status(
    app: &AppHandle,
    build_id: &str,
    acc: &StatusAccumulator,
    emitted_lines: &mut u64,
) {
    let lines = acc.lines_since(*emitted_lines);
    *emitted_lines = acc.total_lines();
    let steps = acc.steps();
    if lines.is_empty() && steps.is_empty() {
        return;
    }
    let activity = acc.max_vertex_secs().unwrap_or(0).max(now_secs());
    let state = app.state::<AppState>();
    let Some(update) = state.apply_live_cli_progress(build_id, steps, lines, activity) else {
        return;
    };
    if let Err(err) = app.emit(CLI_BUILD_PROGRESS_EVENT, &update) {
        debug!(error = %err, "Failed emitting cli-build-progress");
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn pb_bytes(fn_num: u32, bytes: &[u8], out: &mut Vec<u8>) {
        pb_put_varint((u64::from(fn_num) << 3) | 2, out);
        pb_put_varint(bytes.len() as u64, out);
        out.extend_from_slice(bytes);
    }

    fn pb_varint(fn_num: u32, v: u64, out: &mut Vec<u8>) {
        pb_put_varint(u64::from(fn_num) << 3, out);
        pb_put_varint(v, out);
    }

    fn history_record(
        build_ref: &str,
        tag: &str,
        created: u64,
        completed: Option<u64>,
        err: Option<&str>,
    ) -> Vec<u8> {
        let mut rec = Vec::new();
        pb_bytes(1, build_ref.as_bytes(), &mut rec);
        let mut attr = Vec::new();
        pb_bytes(1, b"name", &mut attr);
        pb_bytes(2, tag.as_bytes(), &mut attr);
        let mut exporter = Vec::new();
        pb_bytes(1, b"image", &mut exporter);
        pb_bytes(2, &attr, &mut exporter);
        pb_bytes(4, &exporter, &mut rec);
        if let Some(msg) = err {
            let mut rpc = Vec::new();
            pb_varint(1, 1, &mut rpc);
            pb_bytes(2, msg.as_bytes(), &mut rpc);
            pb_bytes(5, &rpc, &mut rec);
        }
        let mut ts = Vec::new();
        pb_varint(1, created, &mut ts);
        pb_bytes(6, &ts, &mut rec);
        if let Some(done) = completed {
            let mut ts_done = Vec::new();
            pb_varint(1, done, &mut ts_done);
            pb_bytes(7, &ts_done, &mut rec);
        }
        pb_varint(15, 1, &mut rec);
        pb_varint(16, 3, &mut rec);
        rec
    }

    fn history_event(kind: u64, record: &[u8]) -> Vec<u8> {
        let mut out = Vec::new();
        if kind != 0 {
            pb_varint(1, kind, &mut out);
        }
        pb_bytes(2, record, &mut out);
        out
    }

    #[test]
    fn grpc_frame_round_trips_across_split_chunks() {
        let a = encode_grpc_frame(b"first");
        let b = encode_grpc_frame(b"");
        let c = encode_grpc_frame(&[7u8; 300]);
        let mut wire = Vec::new();
        wire.extend_from_slice(&a);
        wire.extend_from_slice(&b);
        wire.extend_from_slice(&c);

        let mut decoder = GrpcFrameDecoder::default();
        let mut out = Vec::new();
        for chunk in wire.chunks(3) {
            decoder.push(chunk);
            while let Some(msg) = decoder.next_message().expect("valid frames") {
                out.push(msg);
            }
        }
        assert_eq!(out, vec![b"first".to_vec(), Vec::new(), vec![7u8; 300]]);
    }

    #[test]
    fn grpc_decoder_rejects_compressed_and_oversized_frames() {
        let mut compressed = GrpcFrameDecoder::default();
        compressed.push(&[1, 0, 0, 0, 1, 9]);
        assert!(compressed.next_message().is_err());

        let mut huge = GrpcFrameDecoder::default();
        huge.push(&[0, 0xFF, 0xFF, 0xFF, 0xFF]);
        assert!(huge.next_message().is_err());
    }

    #[test]
    fn encodes_history_and_status_requests() {
        assert_eq!(encode_build_history_request(true), vec![0x08, 0x01]);
        assert_eq!(encode_build_history_request(false), Vec::<u8>::new());
        assert_eq!(
            encode_status_request("abc"),
            vec![0x0A, 3, b'a', b'b', b'c']
        );
    }

    #[test]
    fn decodes_started_and_complete_build_history_events() {
        let started = history_event(
            0,
            &history_record("ref-1", "web:dev", 1_800_000_000, None, None),
        );
        let ev = decode_build_history_event(&started).expect("started decodes");
        assert_eq!(ev.kind, HistoryEventKind::Started);
        assert_eq!(ev.build_ref, "ref-1");
        let rec = ev.record.expect("record");
        assert_eq!(rec.status, BuildStatus::Running);
        assert_eq!(rec.tag, "web:dev");
        assert_eq!(rec.source.as_deref(), Some("cli"));

        let complete = history_event(
            1,
            &history_record("ref-1", "web:dev", 1_800_000_000, Some(1_800_000_042), None),
        );
        let ev = decode_build_history_event(&complete).expect("complete decodes");
        assert_eq!(ev.kind, HistoryEventKind::Complete);
        let rec = ev.record.expect("record");
        assert_eq!(rec.status, BuildStatus::Succeeded);
        assert_eq!(rec.duration_ms, 42_000);
        assert_eq!(rec.total_steps, Some(3));

        let cancelled = history_event(
            1,
            &history_record(
                "ref-2",
                "web:dev",
                1_800_000_000,
                Some(1_800_000_005),
                Some("context canceled"),
            ),
        );
        let rec = decode_build_history_event(&cancelled)
            .and_then(|e| e.record)
            .expect("cancelled decodes");
        assert_eq!(rec.status, BuildStatus::Cancelled);

        let mut deleted_record = Vec::new();
        pb_bytes(1, b"ref-3", &mut deleted_record);
        let deleted = decode_build_history_event(&history_event(2, &deleted_record))
            .expect("deleted decodes");
        assert_eq!(deleted.kind, HistoryEventKind::Deleted);
        assert_eq!(deleted.build_ref, "ref-3");
        assert!(deleted.record.is_none());

        assert!(decode_build_history_event(&history_event(9, &deleted_record)).is_none());
        assert!(decode_build_history_event(b"\xff\xff").is_none());
    }

    #[test]
    fn upgrade_status_accepts_101_and_classifies_failures() {
        assert!(parse_upgrade_status(
            b"HTTP/1.1 101 Switching Protocols\r\nConnection: Upgrade\r\nUpgrade: h2c\r\n\r\n"
        )
        .is_ok());
        assert!(matches!(
            parse_upgrade_status(b"HTTP/1.1 404 Not Found\r\n\r\n"),
            Err(GrpcError::Unsupported(_))
        ));
        assert!(matches!(
            parse_upgrade_status(b"HTTP/1.1 503 Service Unavailable\r\n\r\n"),
            Err(GrpcError::Unavailable(_))
        ));
        assert!(matches!(
            parse_upgrade_status(b"garbage"),
            Err(GrpcError::Protocol(_))
        ));
    }

    #[tokio::test]
    async fn upgrade_head_reader_stops_exactly_at_blank_line() {
        let wire =
            b"HTTP/1.1 101 Switching Protocols\r\nUpgrade: h2c\r\n\r\n\x00\x00\x12\x04".to_vec();
        let mut cursor = std::io::Cursor::new(wire);
        let head = read_upgrade_head(&mut cursor).await.expect("head");
        assert!(head.ends_with(b"\r\n\r\n"));
        let mut rest = Vec::new();
        cursor.read_to_end(&mut rest).await.expect("rest");
        assert_eq!(
            rest,
            vec![0x00, 0x00, 0x12, 0x04],
            "HTTP/2 bytes must stay unread"
        );
    }

    /// Minimal stand-in for `dockerd`'s `/grpc` route: HTTP/1.1 `101` upgrade, then an HTTP/2
    /// gRPC server answering `ListenBuildHistory` and `Status` like `BuildKit` does.
    async fn fake_dockerd_grpc(
        mut io: tokio::io::DuplexStream,
        history: Vec<Vec<u8>>,
        status: Vec<Vec<u8>>,
    ) {
        let head = read_upgrade_head(&mut io).await.expect("upgrade head");
        let head_text = String::from_utf8_lossy(&head).to_string();
        assert!(head_text.starts_with("POST /grpc HTTP/1.1\r\n"));
        assert!(head_text.contains("Upgrade: h2c\r\n"));
        assert!(head_text.contains("Connection: Upgrade\r\n"));
        io.write_all(
            b"HTTP/1.1 101 Switching Protocols\r\nConnection: Upgrade\r\nUpgrade: h2c\r\n\r\n",
        )
        .await
        .expect("write 101");

        let mut conn = h2::server::handshake(io)
            .await
            .expect("h2 server handshake");
        while let Some(accepted) = conn.accept().await {
            let Ok((request, mut respond)) = accepted else {
                break;
            };
            let history = history.clone();
            let status = status.clone();
            tokio::spawn(async move {
                let path = request.uri().path().to_string();
                assert_eq!(
                    request
                        .headers()
                        .get("content-type")
                        .and_then(|v| v.to_str().ok()),
                    Some("application/grpc")
                );
                let mut body = request.into_body();
                let mut request_bytes = Vec::new();
                while let Some(chunk) = body.data().await {
                    let chunk = chunk.expect("request chunk");
                    let _ = body.flow_control().release_capacity(chunk.len());
                    request_bytes.extend_from_slice(&chunk);
                }
                let (code, messages) = match path.as_str() {
                    LISTEN_BUILD_HISTORY_PATH => {
                        assert_eq!(
                            request_bytes,
                            encode_grpc_frame(&encode_build_history_request(true))
                        );
                        ("0", history)
                    }
                    STATUS_PATH => {
                        assert_eq!(
                            request_bytes,
                            encode_grpc_frame(&encode_status_request("ref-live"))
                        );
                        ("0", status)
                    }
                    _ => ("12", Vec::new()),
                };
                let response = http::Response::builder()
                    .status(200)
                    .header("content-type", "application/grpc")
                    .body(())
                    .expect("response");
                let mut send = respond
                    .send_response(response, false)
                    .expect("send headers");
                for message in messages {
                    // Split each frame in two DATA frames to exercise re-assembly.
                    let framed = encode_grpc_frame(&message);
                    let (a, b) = framed.split_at(framed.len() / 2);
                    send.send_data(Bytes::copy_from_slice(a), false)
                        .expect("data a");
                    send.send_data(Bytes::copy_from_slice(b), false)
                        .expect("data b");
                }
                let mut trailers = http::HeaderMap::new();
                trailers.insert("grpc-status", http::HeaderValue::from_static(code));
                send.send_trailers(trailers).expect("trailers");
            });
        }
    }

    #[tokio::test]
    async fn h2c_upgrade_listen_build_history_and_status_end_to_end() {
        let started = history_event(
            0,
            &history_record("ref-live", "web:dev", 1_800_000_000, None, None),
        );
        let complete = history_event(
            1,
            &history_record(
                "ref-live",
                "web:dev",
                1_800_000_000,
                Some(1_800_000_009),
                None,
            ),
        );
        let mut vertex = Vec::new();
        pb_bytes(1, b"sha256:vtx", &mut vertex);
        pb_bytes(3, b"[2/2] RUN sleep 3 && echo step1", &mut vertex);
        let mut ts = Vec::new();
        pb_varint(1, 1_800_000_001, &mut ts);
        pb_bytes(5, &ts, &mut vertex);
        let mut status_vertex = Vec::new();
        pb_bytes(1, &vertex, &mut status_vertex);
        let mut log = Vec::new();
        pb_bytes(1, b"sha256:vtx", &mut log);
        pb_bytes(4, b"\x1b[32mstep1\x1b[0m\n", &mut log);
        let mut status_log = Vec::new();
        pb_bytes(3, &log, &mut status_log);

        let (client_io, server_io) = tokio::io::duplex(64 * 1024);
        let server = tokio::spawn(fake_dockerd_grpc(
            server_io,
            vec![started, complete],
            vec![status_vertex, status_log],
        ));

        let connection = connect_over_io(Box::new(client_io))
            .await
            .expect("h2c upgrade + handshake");

        let mut history = open_server_stream(
            &connection.send,
            LISTEN_BUILD_HISTORY_PATH,
            &encode_build_history_request(true),
        )
        .await
        .expect("ListenBuildHistory opens");
        let first = history.next_message().await.expect("ok").expect("STARTED");
        let first = decode_build_history_event(&first).expect("decodes");
        assert_eq!(first.kind, HistoryEventKind::Started);
        assert_eq!(first.build_ref, "ref-live");

        let mut status = open_server_stream(
            &connection.send,
            STATUS_PATH,
            &encode_status_request("ref-live"),
        )
        .await
        .expect("Status opens on the same connection");
        let mut acc = StatusAccumulator::default();
        while let Some(message) = status.next_message().await.expect("status ok") {
            acc.apply_status_response(&message);
        }
        let steps = acc.steps();
        assert_eq!(steps.len(), 1);
        assert_eq!(steps[0].command, "[2/2] RUN sleep 3 && echo step1");
        assert_eq!(steps[0].status, BuildStatus::Running);
        assert_eq!(acc.lines_since(0), vec!["step1".to_string()]);

        let second = history.next_message().await.expect("ok").expect("COMPLETE");
        let second = decode_build_history_event(&second).expect("decodes");
        assert_eq!(second.kind, HistoryEventKind::Complete);
        assert_eq!(
            second.record.map(|r| r.status),
            Some(BuildStatus::Succeeded)
        );
        assert!(history
            .next_message()
            .await
            .expect("clean trailers")
            .is_none());

        let unknown =
            open_server_stream(&connection.send, "/moby.buildkit.v1.Control/Nope", &[]).await;
        let unknown_result = match unknown {
            Ok(mut stream) => stream.next_message().await.map(|_| ()),
            Err(err) => Err(err),
        };
        assert!(matches!(unknown_result, Err(GrpcError::Unsupported(_))));

        drop(connection);
        let _ = tokio::time::timeout(Duration::from_secs(2), server).await;
    }

    #[tokio::test]
    async fn rejected_upgrade_reports_unsupported_without_panicking() {
        let (client_io, mut server_io) = tokio::io::duplex(4 * 1024);
        let server = tokio::spawn(async move {
            let _ = read_upgrade_head(&mut server_io).await;
            let _ = server_io
                .write_all(b"HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\n\r\n")
                .await;
        });
        let result = connect_over_io(Box::new(client_io)).await;
        assert!(matches!(result, Err(GrpcError::Unsupported(_))));
        let _ = server.await;
    }

    #[test]
    fn grpc_status_parsing_from_trailers() {
        let mut headers = http::HeaderMap::new();
        assert!(grpc_status_from_headers(&headers).is_none());
        assert!(check_grpc_status(&headers).is_ok());
        headers.insert("grpc-status", http::HeaderValue::from_static("12"));
        headers.insert(
            "grpc-message",
            http::HeaderValue::from_static("unknown method"),
        );
        assert_eq!(
            grpc_status_from_headers(&headers),
            Some((12, "unknown method".to_string()))
        );
        assert!(matches!(
            check_grpc_status(&headers),
            Err(GrpcError::Unsupported(_))
        ));
        headers.insert("grpc-status", http::HeaderValue::from_static("14"));
        assert!(matches!(
            check_grpc_status(&headers),
            Err(GrpcError::Status { code: 14, .. })
        ));
    }

    #[test]
    fn resolves_named_pipe_and_loopback_endpoints() {
        assert_eq!(
            resolve_grpc_endpoint("//./pipe/keel_docker_engine"),
            Some(GrpcEndpoint::NamedPipe(
                r"\\.\pipe\keel_docker_engine".to_string()
            ))
        );
        assert_eq!(
            resolve_grpc_endpoint("npipe:////./pipe/docker_engine"),
            Some(GrpcEndpoint::NamedPipe(
                r"\\.\pipe\docker_engine".to_string()
            ))
        );
        assert_eq!(
            resolve_grpc_endpoint("http://127.0.0.1:23750"),
            Some(GrpcEndpoint::Tcp("127.0.0.1:23750".to_string()))
        );
        assert_eq!(resolve_grpc_endpoint("unix:///var/run/docker.sock"), None);
        assert_eq!(resolve_grpc_endpoint(""), None);
    }

    #[test]
    fn sleep_guard_never_connects_while_sleeping_waking_offline_or_cancelled() {
        let online = ConnectGate {
            has_client: true,
            ..ConnectGate::default()
        };
        assert!(online.allows_connect());
        assert!(!ConnectGate {
            cancelled: true,
            ..online
        }
        .allows_connect());
        assert!(!ConnectGate {
            has_client: false,
            ..online
        }
        .allows_connect());
        assert!(!ConnectGate {
            pipe_sleeping: true,
            ..online
        }
        .allows_connect());
        assert!(!ConnectGate {
            pipe_waking: true,
            ..online
        }
        .allows_connect());
    }

    #[test]
    fn reconnect_backoff_grows_resets_and_caps() {
        let failed = next_failure_count(0, SessionOutcome::Failed);
        assert_eq!(failed, 1);
        assert_eq!(next_failure_count(failed, SessionOutcome::Failed), 2);
        assert_eq!(
            next_failure_count(
                5,
                SessionOutcome::Ended {
                    received_events: true
                }
            ),
            0
        );
        assert_eq!(
            next_failure_count(
                2,
                SessionOutcome::Ended {
                    received_events: false
                }
            ),
            3
        );
        assert_eq!(
            next_failure_count(1, SessionOutcome::Unsupported),
            UNSUPPORTED_FAILURE_WEIGHT
        );
        assert_eq!(
            RECONNECT_BACKOFF.delay_for_attempt(1),
            Duration::from_secs(1)
        );
        assert_eq!(
            RECONNECT_BACKOFF.delay_for_attempt(3),
            Duration::from_secs(4)
        );
        assert_eq!(
            RECONNECT_BACKOFF.delay_for_attempt(UNSUPPORTED_FAILURE_WEIGHT),
            Duration::from_secs(30)
        );
    }
}
