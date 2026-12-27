//! Authenticated WebSocket ingress for normalized targets and calibrated servo angles.

use std::collections::BTreeMap;
use std::fmt::Write as _;
use std::net::SocketAddr;
use std::sync::Arc;
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::time::Duration;

use axum::Router;
use axum::extract::State;
use axum::extract::ws::{Message, WebSocket, WebSocketUpgrade};
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use axum::routing::get;
use face_control::{AlgorithmReleaseReason, ControlService};
use futures_util::StreamExt;
use serde::{Deserialize, Serialize};
use thiserror::Error;
use tokio::net::TcpListener;
use tokio::sync::{Notify, watch};
use tokio::task::JoinHandle;
use tokio::time::{self, Instant};

const PROTOCOL_VERSION: u32 = 1;
const MAX_MESSAGE_SIZE: usize = 64 * 1024;
const MAX_CONNECTIONS: usize = 16;
const HELLO_TIMEOUT: Duration = Duration::from_secs(2);
const WRITE_TIMEOUT: Duration = Duration::from_secs(1);

#[derive(Debug, Clone, Copy)]
/// Listener and target-liveness settings supplied by the control host.
pub struct ServerConfig {
    /// Explicit socket address; use a loopback address unless LAN access is intended.
    pub listen: SocketAddr,
    /// How long the last valid full target snapshot remains authoritative.
    pub algorithm_timeout: Duration,
}

impl Default for ServerConfig {
    fn default() -> Self {
        Self {
            listen: SocketAddr::from(([127, 0, 0, 1], 0)),
            algorithm_timeout: Duration::from_millis(500),
        }
    }
}

#[derive(Debug, Error)]
/// Failure to start, run, or safely stop the algorithm input service.
pub enum ServerError {
    #[error("algorithm timeout must be greater than zero")]
    ZeroTimeout,
    #[error("algorithm timeout is too large to encode in protocol v1")]
    TimeoutTooLarge,
    #[error("failed to bind control server to {address}: {source}")]
    Bind {
        address: SocketAddr,
        #[source]
        source: std::io::Error,
    },
    #[error("control server task failed: {0}")]
    Task(#[from] tokio::task::JoinError),
    #[error("control server failed: {0}")]
    Serve(#[source] std::io::Error),
    #[error("control cleanup failed: {0}")]
    Cleanup(String),
}

/// A running server and its per-process credential.
pub struct ServerHandle {
    local_addr: SocketAddr,
    token: String,
    shutdown: watch::Sender<bool>,
    task: Option<JoinHandle<Result<(), ServerError>>>,
    status: Arc<Mutex<StatusState>>,
}

impl ServerHandle {
    pub fn local_addr(&self) -> SocketAddr {
        self.local_addr
    }

    /// Returns the per-process credential that must be sent in the first message.
    pub fn token(&self) -> &str {
        &self.token
    }

    /// Returns a point-in-time view of the authenticated algorithm client.
    pub fn status(&self) -> ServerStatus {
        self.status
            .lock()
            .expect("server status mutex poisoned")
            .get()
    }

    pub async fn shutdown(mut self) -> Result<(), ServerError> {
        let _ = self.shutdown.send(true);
        self.task
            .take()
            .expect("server task is present until shutdown")
            .await??;
        Ok(())
    }
}

impl Drop for ServerHandle {
    fn drop(&mut self) {
        let _ = self.shutdown.send(true);
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
/// Point-in-time service state intended for host UI and diagnostics.
pub struct ServerStatus {
    /// The authenticated client, if one currently owns the client slot.
    pub client: Option<AlgorithmClientStatus>,
    /// Most recent cleanup error; control claims are still released on such errors.
    pub last_error: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
/// Runtime state for the single authenticated algorithm client.
pub struct AlgorithmClientStatus {
    /// Validated identifier supplied in the hello message.
    pub client_id: String,
    /// Whether the last accepted snapshot expired.
    pub timed_out: bool,
    /// Age of the last accepted target snapshot, when one exists.
    pub last_valid_target_ago: Option<Duration>,
}

#[derive(Default)]
struct StatusState {
    client_id: Option<String>,
    timed_out: bool,
    last_valid_target_at: Option<Instant>,
    last_error: Option<String>,
}

impl StatusState {
    fn get(&self) -> ServerStatus {
        ServerStatus {
            client: self
                .client_id
                .as_ref()
                .map(|client_id| AlgorithmClientStatus {
                    client_id: client_id.clone(),
                    timed_out: self.timed_out,
                    last_valid_target_ago: self.last_valid_target_at.map(|at| at.elapsed()),
                }),
            last_error: self.last_error.clone(),
        }
    }
}

#[derive(Clone)]
struct AppState {
    control: Arc<ControlService>,
    token: Arc<str>,
    algorithm_timeout: Duration,
    client_active: Arc<AtomicBool>,
    connections: Arc<Connections>,
    shutdown: watch::Receiver<bool>,
    status: Arc<Mutex<StatusState>>,
}

#[derive(Default)]
struct Connections {
    count: AtomicUsize,
    empty: Notify,
}

struct ConnectionGuard(Arc<Connections>);

impl ConnectionGuard {
    fn acquire(connections: &Arc<Connections>) -> Option<Self> {
        connections
            .count
            .fetch_update(Ordering::AcqRel, Ordering::Acquire, |count| {
                (count < MAX_CONNECTIONS).then_some(count + 1)
            })
            .ok()
            .map(|_| Self(Arc::clone(connections)))
    }
}

impl Drop for ConnectionGuard {
    fn drop(&mut self) {
        if self.0.count.fetch_sub(1, Ordering::AcqRel) == 1 {
            self.0.empty.notify_waiters();
        }
    }
}

impl Connections {
    async fn wait_empty(&self) {
        while self.count.load(Ordering::Acquire) != 0 {
            self.empty.notified().await;
        }
    }
}

struct ClientLease(Arc<AtomicBool>);

impl ClientLease {
    fn acquire(active: &Arc<AtomicBool>) -> Option<Self> {
        active
            .compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire)
            .ok()
            .map(|_| Self(Arc::clone(active)))
    }
}

impl Drop for ClientLease {
    fn drop(&mut self) {
        self.0.store(false, Ordering::Release);
    }
}

/// Binds the listener, generates an ephemeral token, and starts serving protocol v1.
pub async fn start(
    control: Arc<ControlService>,
    config: ServerConfig,
) -> Result<ServerHandle, ServerError> {
    if config.algorithm_timeout.is_zero() {
        return Err(ServerError::ZeroTimeout);
    }
    if config.algorithm_timeout.as_millis() > u64::MAX.into() {
        return Err(ServerError::TimeoutTooLarge);
    }

    let listener = TcpListener::bind(config.listen)
        .await
        .map_err(|source| ServerError::Bind {
            address: config.listen,
            source,
        })?;
    let local_addr = listener.local_addr().map_err(|source| ServerError::Bind {
        address: config.listen,
        source,
    })?;
    let token = generate_token();
    let (shutdown, shutdown_rx) = watch::channel(false);
    let connections = Arc::new(Connections::default());
    let status = Arc::new(Mutex::new(StatusState::default()));
    let state = AppState {
        control,
        token: Arc::from(token.as_str()),
        algorithm_timeout: config.algorithm_timeout,
        client_active: Arc::new(AtomicBool::new(false)),
        connections: Arc::clone(&connections),
        shutdown: shutdown_rx.clone(),
        status: Arc::clone(&status),
    };
    let app = Router::new()
        .route("/v1/control", get(upgrade))
        .with_state(state);
    let task_status = Arc::clone(&status);
    let task = tokio::spawn(async move {
        axum::serve(listener, app)
            .with_graceful_shutdown(wait_for_shutdown(shutdown_rx))
            .await
            .map_err(ServerError::Serve)?;
        connections.wait_empty().await;
        let cleanup_error = task_status
            .lock()
            .expect("server status mutex poisoned")
            .last_error
            .clone();
        cleanup_error.map_or(Ok(()), |error| Err(ServerError::Cleanup(error)))
    });

    Ok(ServerHandle {
        local_addr,
        token,
        shutdown,
        task: Some(task),
        status,
    })
}

async fn wait_for_shutdown(mut shutdown: watch::Receiver<bool>) {
    if !*shutdown.borrow() {
        let _ = shutdown.changed().await;
    }
}

async fn upgrade(ws: WebSocketUpgrade, State(state): State<AppState>) -> Response {
    let Some(connection) = ConnectionGuard::acquire(&state.connections) else {
        return StatusCode::SERVICE_UNAVAILABLE.into_response();
    };
    ws.max_message_size(MAX_MESSAGE_SIZE)
        .max_frame_size(MAX_MESSAGE_SIZE)
        .on_upgrade(move |socket| serve_client(socket, state, connection))
}

async fn serve_client(mut socket: WebSocket, state: AppState, _connection: ConnectionGuard) {
    let client_id = match receive_hello(&mut socket, &state).await {
        Ok(client_id) => client_id,
        Err(()) => return,
    };
    let Some(_lease) = ClientLease::acquire(&state.client_active) else {
        send_error(
            &mut socket,
            "busy",
            "another algorithm client is connected",
            true,
        )
        .await;
        return;
    };
    if state.control.algorithm_connected(&client_id).is_err() {
        send_error(&mut socket, "internal", "failed to record connection", true).await;
        return;
    }
    {
        let mut status = state.status.lock().expect("server status mutex poisoned");
        status.client_id = Some(client_id);
        status.timed_out = false;
        status.last_valid_target_at = None;
    }
    if send_json(
        &mut socket,
        &ServerMessage::Welcome {
            protocol_version: PROTOCOL_VERSION,
            config_sha256: state.control.config_sha256(),
            algorithm_timeout_ms: state.algorithm_timeout.as_millis(),
            channels: state.control.channels(),
        },
    )
    .await
    .is_err()
    {
        release_and_record(&state, AlgorithmReleaseReason::Disconnected);
        clear_client_status(&state);
        return;
    }

    let mut shutdown = state.shutdown.clone();
    let mut deadline: Option<Instant> = None;
    let mut last_sequence = None;
    let release_reason = loop {
        tokio::select! {
            biased;
            changed = shutdown.changed() => {
                let _ = changed;
                break AlgorithmReleaseReason::ServerStopped;
            }
            _ = wait_for_deadline(deadline), if deadline.is_some() => {
                release_and_record(&state, AlgorithmReleaseReason::TimedOut);
                state.status.lock().expect("server status mutex poisoned").timed_out = true;
                deadline = None;
            }
            message = socket.next() => {
                match handle_message(message, &mut socket, &state, &mut last_sequence).await {
                    MessageOutcome::TargetsAccepted => {
                        deadline = Some(Instant::now() + state.algorithm_timeout);
                    }
                    MessageOutcome::Released => deadline = None,
                    MessageOutcome::Continue => {}
                    MessageOutcome::Disconnected => break AlgorithmReleaseReason::Disconnected,
                }
            }
        }
    };
    release_and_record(&state, release_reason);
    clear_client_status(&state);
}

fn release_and_record(state: &AppState, reason: AlgorithmReleaseReason) {
    if let Err(error) = state.control.release_algorithm(reason) {
        state
            .status
            .lock()
            .expect("server status mutex poisoned")
            .last_error = Some(error.to_string());
    }
}

fn clear_client_status(state: &AppState) {
    let mut status = state.status.lock().expect("server status mutex poisoned");
    status.client_id = None;
    status.timed_out = false;
    status.last_valid_target_at = None;
}

async fn wait_for_deadline(deadline: Option<Instant>) {
    if let Some(deadline) = deadline {
        time::sleep_until(deadline).await;
    }
}

async fn receive_hello(socket: &mut WebSocket, state: &AppState) -> Result<String, ()> {
    let message = match time::timeout(HELLO_TIMEOUT, socket.next()).await {
        Ok(Some(Ok(Message::Text(text)))) => text,
        Ok(Some(Ok(_))) => {
            send_error(
                socket,
                "invalid_message",
                "first message must be a text hello",
                true,
            )
            .await;
            return Err(());
        }
        Ok(Some(Err(_)) | None) => return Err(()),
        Err(_) => {
            send_error(
                socket,
                "hello_timeout",
                "hello was not received in time",
                true,
            )
            .await;
            return Err(());
        }
    };
    let hello: ClientMessage = match serde_json::from_str(&message) {
        Ok(message) => message,
        Err(error) => {
            send_error(socket, "invalid_message", &error.to_string(), true).await;
            return Err(());
        }
    };
    let ClientMessage::Hello {
        protocol_version,
        client_id,
        token,
    } = hello
    else {
        send_error(
            socket,
            "invalid_message",
            "first message must be hello",
            true,
        )
        .await;
        return Err(());
    };
    if protocol_version != PROTOCOL_VERSION {
        send_error(
            socket,
            "unsupported_version",
            "unsupported protocol version",
            true,
        )
        .await;
        return Err(());
    }
    if token.as_bytes() != state.token.as_bytes() {
        send_error(socket, "unauthorized", "invalid token", true).await;
        return Err(());
    }
    if let Err(error) = validate_client_id(&client_id) {
        send_error(socket, "invalid_client_id", error, true).await;
        return Err(());
    }
    Ok(client_id)
}

fn validate_client_id(client_id: &str) -> Result<(), &'static str> {
    if client_id.is_empty() || client_id.len() > 64 {
        return Err("clientId must contain 1..64 ASCII characters");
    }
    if !client_id
        .bytes()
        .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_' | b'.'))
    {
        return Err("clientId contains unsupported characters");
    }
    Ok(())
}

enum MessageOutcome {
    TargetsAccepted,
    Released,
    Continue,
    Disconnected,
}

async fn handle_message(
    message: Option<Result<Message, axum::Error>>,
    socket: &mut WebSocket,
    state: &AppState,
    last_sequence: &mut Option<u64>,
) -> MessageOutcome {
    let Some(Ok(message)) = message else {
        return MessageOutcome::Disconnected;
    };
    let Message::Text(text) = message else {
        return if matches!(message, Message::Ping(_) | Message::Pong(_)) {
            MessageOutcome::Continue
        } else {
            send_error(socket, "invalid_message", "message must be text", false).await;
            MessageOutcome::Continue
        };
    };
    let message: ClientMessage = match serde_json::from_str(&text) {
        Ok(message) => message,
        Err(error) => {
            send_error(socket, "invalid_message", &error.to_string(), false).await;
            return MessageOutcome::Continue;
        }
    };
    match message {
        ClientMessage::Targets {
            sequence,
            ref values,
        }
        | ClientMessage::Angles {
            sequence,
            ref values,
        } => {
            if last_sequence.is_some_and(|previous| sequence <= previous) {
                send_error(
                    socket,
                    "invalid_sequence",
                    "sequence must strictly increase",
                    false,
                )
                .await;
                return MessageOutcome::Continue;
            }
            let result = if matches!(message, ClientMessage::Angles { .. }) {
                state.control.set_algorithm_angles(values)
            } else {
                state.control.set_algorithm_targets(values)
            };
            if let Err(error) = result {
                send_error(socket, "invalid_target", &error.to_string(), false).await;
                return MessageOutcome::Continue;
            }
            *last_sequence = Some(sequence);
            {
                let mut status = state.status.lock().expect("server status mutex poisoned");
                status.timed_out = false;
                status.last_valid_target_at = Some(Instant::now());
            }
            if send_json(socket, &ServerMessage::Ack { sequence })
                .await
                .is_err()
            {
                MessageOutcome::Disconnected
            } else {
                MessageOutcome::TargetsAccepted
            }
        }
        ClientMessage::Release => {
            release_and_record(state, AlgorithmReleaseReason::ClientRelease);
            let mut status = state.status.lock().expect("server status mutex poisoned");
            status.timed_out = false;
            status.last_valid_target_at = None;
            MessageOutcome::Released
        }
        ClientMessage::Hello { .. } => {
            send_error(
                socket,
                "invalid_message",
                "hello may only be sent once",
                false,
            )
            .await;
            MessageOutcome::Continue
        }
    }
}

#[derive(Deserialize)]
#[serde(tag = "type", rename_all = "camelCase", deny_unknown_fields)]
enum ClientMessage {
    Hello {
        #[serde(rename = "protocolVersion")]
        protocol_version: u32,
        #[serde(rename = "clientId")]
        client_id: String,
        token: String,
    },
    Targets {
        sequence: u64,
        values: BTreeMap<String, f32>,
    },
    Angles {
        sequence: u64,
        values: BTreeMap<String, f32>,
    },
    Release,
}

#[derive(Serialize)]
#[serde(tag = "type", rename_all = "camelCase")]
enum ServerMessage<'a> {
    Welcome {
        #[serde(rename = "protocolVersion")]
        protocol_version: u32,
        #[serde(rename = "configSha256")]
        config_sha256: &'a str,
        #[serde(rename = "algorithmTimeoutMs")]
        algorithm_timeout_ms: u128,
        channels: Vec<face_control::MotorChannel>,
    },
    Ack {
        sequence: u64,
    },
    Error {
        code: &'a str,
        message: &'a str,
        fatal: bool,
    },
}

async fn send_error(socket: &mut WebSocket, code: &str, message: &str, fatal: bool) {
    let _ = send_json(
        socket,
        &ServerMessage::Error {
            code,
            message,
            fatal,
        },
    )
    .await;
    if fatal {
        let _ = time::timeout(WRITE_TIMEOUT, socket.send(Message::Close(None))).await;
    }
}

async fn send_json(socket: &mut WebSocket, message: &ServerMessage<'_>) -> Result<(), ()> {
    let text = serde_json::to_string(message).expect("server messages are serializable");
    match time::timeout(WRITE_TIMEOUT, socket.send(Message::Text(text.into()))).await {
        Ok(Ok(())) => Ok(()),
        Ok(Err(_)) | Err(_) => Err(()),
    }
}

fn generate_token() -> String {
    let bytes: [u8; 32] = rand::random();
    let mut token = String::with_capacity(bytes.len() * 2);
    for byte in bytes {
        write!(&mut token, "{byte:02x}").expect("writing to a String cannot fail");
    }
    token
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;

    use face_control::{Source, load_config};
    use futures_util::{SinkExt, StreamExt};
    use serde_json::{Value, json};
    use tempfile::TempDir;
    use tokio::net::TcpStream;
    use tokio_tungstenite::tungstenite::Message as ClientFrame;
    use tokio_tungstenite::{MaybeTlsStream, WebSocketStream, connect_async};

    use super::*;

    type Client = WebSocketStream<MaybeTlsStream<TcpStream>>;

    fn service() -> (Arc<ControlService>, TempDir) {
        let root = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../..");
        let temp = tempfile::tempdir().unwrap();
        let control = ControlService::new(
            load_config(&root.join("config/face.toml")).unwrap(),
            root.join("config"),
            temp.path().into(),
        )
        .unwrap();
        (Arc::new(control), temp)
    }

    async fn connect(handle: &ServerHandle) -> Client {
        let url = format!("ws://{}/v1/control", handle.local_addr());
        connect_async(url).await.unwrap().0
    }

    async fn send(client: &mut Client, value: Value) {
        client
            .send(ClientFrame::Text(value.to_string().into()))
            .await
            .unwrap();
    }

    async fn receive(client: &mut Client) -> Value {
        let frame = time::timeout(Duration::from_secs(1), client.next())
            .await
            .unwrap()
            .unwrap()
            .unwrap();
        let ClientFrame::Text(text) = frame else {
            panic!("expected text frame, got {frame:?}");
        };
        serde_json::from_str(&text).unwrap()
    }

    async fn hello(client: &mut Client, token: &str) -> Value {
        send(
            client,
            json!({
                "type": "hello",
                "protocolVersion": 1,
                "clientId": "test-model",
                "token": token,
            }),
        )
        .await;
        receive(client).await
    }

    #[tokio::test]
    async fn authenticates_and_allows_only_one_client() {
        let (control, _temp) = service();
        let handle = start(Arc::clone(&control), ServerConfig::default())
            .await
            .unwrap();

        let mut unauthorized = connect(&handle).await;
        let error = hello(&mut unauthorized, "wrong-token").await;
        assert_eq!(error["code"], "unauthorized");
        assert_eq!(error["fatal"], true);
        drop(unauthorized);

        let mut first = connect(&handle).await;
        let token = handle.token().to_string();
        let welcome = hello(&mut first, &token).await;
        assert_eq!(welcome["type"], "welcome");
        assert_eq!(welcome["protocolVersion"], 1);
        assert_eq!(welcome["configSha256"], control.config_sha256());
        assert_eq!(handle.status().client.unwrap().client_id, "test-model");

        let mut second = connect(&handle).await;
        let error = hello(&mut second, &token).await;
        assert_eq!(error["code"], "busy");
        assert_eq!(error["fatal"], true);

        drop(first);
        handle.shutdown().await.unwrap();
    }

    #[tokio::test]
    async fn angles_use_output_units_and_share_snapshot_rules() {
        let (control, _temp) = service();
        let handle = start(Arc::clone(&control), ServerConfig::default())
            .await
            .unwrap();
        let mut client = connect(&handle).await;
        hello(&mut client, handle.token()).await;
        let channels = control.channels();
        let motor = channels
            .iter()
            .find(|c| c.enabled && c.offset != 0.0)
            .unwrap();
        let retired = channels.iter().find(|c| !c.enabled).unwrap();
        send(
            &mut client,
            json!({"type":"angles","sequence":1,"values":{motor.name.clone():motor.min_applied}}),
        )
        .await;
        assert_eq!(receive(&mut client).await["sequence"], 1);
        let state = control.runtime_state();
        assert_eq!(state.target_logical[motor.id], motor.min_logical);
        assert_eq!(state.target_applied[motor.id], motor.min_applied);
        for invalid in [
            json!({motor.name.clone():motor.max_applied + 1.0}),
            json!({motor.name.clone():motor.max_applied, retired.name.clone():retired.neutral_applied}),
        ] {
            send(
                &mut client,
                json!({"type":"angles","sequence":2,"values":invalid}),
            )
            .await;
            assert_eq!(receive(&mut client).await["code"], "invalid_target");
            assert_eq!(
                control.runtime_state().target_applied[motor.id],
                motor.min_applied
            );
        }
        send(
            &mut client,
            json!({"type":"targets","sequence":1,"values":{}}),
        )
        .await;
        assert_eq!(receive(&mut client).await["code"], "invalid_sequence");
        send(
            &mut client,
            json!({"type":"angles","sequence":2,"values":{}}),
        )
        .await;
        assert_eq!(receive(&mut client).await["sequence"], 2);
        assert_eq!(control.runtime_state().owners[motor.id], None);
        handle.shutdown().await.unwrap();
    }

    #[tokio::test]
    async fn coupled_followers_must_match_their_master() {
        let (control, _temp) = service();
        let handle = start(Arc::clone(&control), ServerConfig::default())
            .await
            .unwrap();
        let mut client = connect(&handle).await;
        hello(&mut client, handle.token()).await;

        // jaw_left follows jaw_right_lower: 255 deg on the master implies 159.
        for values in [
            json!({"jaw_right_lower": 255.0, "jaw_left": 152.0}),
            json!({"jaw_left": 159.0}),
        ] {
            send(
                &mut client,
                json!({"type":"angles","sequence":1,"values":values}),
            )
            .await;
            let reply = receive(&mut client).await;
            assert_eq!(reply["code"], "invalid_target");
            assert!(
                reply["message"].as_str().unwrap().contains("jaw_left"),
                "{reply}"
            );
            assert_eq!(control.runtime_state().owners[27], None);
        }

        send(
            &mut client,
            json!({"type":"angles","sequence":1,"values":{"jaw_right_lower": 255.0, "jaw_left": 159.0}}),
        )
        .await;
        assert_eq!(receive(&mut client).await["sequence"], 1);
        let state = control.runtime_state();
        assert_eq!(state.owners[27], Some(Source::Algorithm));
        assert_eq!(state.target_applied[27], 159.0);
        handle.shutdown().await.unwrap();
    }

    #[tokio::test]
    async fn valid_targets_refresh_timeout_but_invalid_targets_do_not() {
        let (control, _temp) = service();
        let handle = start(
            Arc::clone(&control),
            ServerConfig {
                algorithm_timeout: Duration::from_millis(120),
                ..ServerConfig::default()
            },
        )
        .await
        .unwrap();
        let token = handle.token().to_string();
        let mut client = connect(&handle).await;
        hello(&mut client, &token).await;
        let motor = control
            .channels()
            .into_iter()
            .find(|channel| channel.enabled)
            .unwrap();

        send(
            &mut client,
            json!({"type": "targets", "sequence": 1, "values": {motor.name.clone(): 0.5}}),
        )
        .await;
        assert_eq!(receive(&mut client).await["sequence"], 1);
        assert_eq!(
            control.runtime_state().owners[motor.id],
            Some(Source::Algorithm)
        );

        time::sleep(Duration::from_millis(70)).await;
        send(
            &mut client,
            json!({"type": "targets", "sequence": 2, "values": {"unknown": 0.0}}),
        )
        .await;
        assert_eq!(receive(&mut client).await["code"], "invalid_target");
        time::sleep(Duration::from_millis(80)).await;
        assert_eq!(control.runtime_state().owners[motor.id], None);
        assert!(handle.status().client.unwrap().timed_out);

        send(
            &mut client,
            json!({"type": "targets", "sequence": 2, "values": {motor.name: -0.5}}),
        )
        .await;
        assert_eq!(receive(&mut client).await["sequence"], 2);
        assert_eq!(
            control.runtime_state().owners[motor.id],
            Some(Source::Algorithm)
        );
        assert!(!handle.status().client.unwrap().timed_out);

        send(
            &mut client,
            json!({"type": "targets", "sequence": 2, "values": {}}),
        )
        .await;
        assert_eq!(receive(&mut client).await["code"], "invalid_sequence");
        assert_eq!(
            control.runtime_state().owners[motor.id],
            Some(Source::Algorithm)
        );

        send(&mut client, json!({"type": "release"})).await;
        time::sleep(Duration::from_millis(10)).await;
        assert_eq!(control.runtime_state().owners[motor.id], None);
        assert!(handle.status().client.is_some());

        let address = handle.local_addr();
        handle.shutdown().await.unwrap();
        assert_eq!(control.runtime_state().owners[motor.id], None);
        assert!(TcpStream::connect(address).await.is_err());
    }
}
