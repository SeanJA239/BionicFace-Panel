use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex as StdMutex};
use std::time::Duration;

use face_control::{
    ChannelCoupling, ControlService, LibrarySummary, MotorChannel, RuntimeState, TransportStatus,
    UdpControlFrame,
};
use face_control_server::{AlgorithmClientStatus, ServerConfig, ServerHandle};
use serde::Serialize;
use tauri::{Manager, State};
use tokio::sync::Mutex as AsyncMutex;
use tracing::{info, warn};

type Service<'a> = State<'a, Arc<ControlService>>;
type Algorithm<'a> = State<'a, AlgorithmInput>;
type CommandResult<T> = Result<T, String>;

const ALGORITHM_PORT: u16 = 7000;
const ALGORITHM_TIMEOUT: Duration = Duration::from_millis(500);

struct AlgorithmInput {
    operation: AsyncMutex<()>,
    server: StdMutex<Option<ServerHandle>>,
    exiting: AtomicBool,
}

impl Default for AlgorithmInput {
    fn default() -> Self {
        Self {
            operation: AsyncMutex::new(()),
            server: StdMutex::new(None),
            exiting: AtomicBool::new(false),
        }
    }
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct AlgorithmInputStatus {
    running: bool,
    listen: Option<String>,
    token: Option<String>,
    client: Option<AlgorithmClientStatusDto>,
    last_error: Option<String>,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct AlgorithmClientStatusDto {
    client_id: String,
    timed_out: bool,
    last_valid_target_ago_ms: Option<u64>,
}

impl From<AlgorithmClientStatus> for AlgorithmClientStatusDto {
    fn from(status: AlgorithmClientStatus) -> Self {
        Self {
            client_id: status.client_id,
            timed_out: status.timed_out,
            last_valid_target_ago_ms: status
                .last_valid_target_ago
                .map(|duration| duration.as_millis().min(u64::MAX.into()) as u64),
        }
    }
}

fn to_command_error(err: anyhow::Error) -> String {
    format!("{err:#}")
}

// Runs off the main thread: the handshake blocks for up to a second.
#[tauri::command]
async fn connect_pi(
    service: Service<'_>,
    algorithm: Algorithm<'_>,
    endpoint: String,
) -> CommandResult<TransportStatus> {
    let _operation = algorithm.operation.lock().await;
    stop_algorithm_server(&algorithm).await?;
    let service = Arc::clone(&service);
    tauri::async_runtime::spawn_blocking(move || service.connect(&endpoint))
        .await
        .map_err(|error| error.to_string())?
        .map_err(to_command_error)
}

#[tauri::command]
async fn disconnect_pi(service: Service<'_>, algorithm: Algorithm<'_>) -> CommandResult<()> {
    let _operation = algorithm.operation.lock().await;
    shutdown_host(&algorithm, &service).await
}

#[tauri::command]
async fn start_algorithm_input(
    service: Service<'_>,
    algorithm: Algorithm<'_>,
    lan: bool,
    port: Option<u16>,
) -> CommandResult<AlgorithmInputStatus> {
    let _operation = algorithm.operation.lock().await;
    if !service.transport_status().connected {
        return Err("connect to the Raspberry Pi before starting algorithm input".into());
    }

    if algorithm
        .server
        .lock()
        .expect("algorithm server mutex poisoned")
        .is_some()
    {
        return Err("algorithm input is already running".into());
    }
    let listen = algorithm_listen(lan, port)?;
    let handle = face_control_server::start(
        Arc::clone(&service),
        ServerConfig {
            listen,
            algorithm_timeout: ALGORITHM_TIMEOUT,
        },
    )
    .await
    .map_err(|error| error.to_string())?;

    if !service.transport_status().connected {
        handle.shutdown().await.map_err(|error| error.to_string())?;
        return Err("Raspberry Pi disconnected while algorithm input was starting".into());
    }
    let mut server = algorithm
        .server
        .lock()
        .expect("algorithm server mutex poisoned");
    *server = Some(handle);
    Ok(algorithm_status(server.as_ref(), true))
}

#[tauri::command]
async fn stop_algorithm_input(algorithm: Algorithm<'_>) -> CommandResult<()> {
    let _operation = algorithm.operation.lock().await;
    stop_algorithm_server(&algorithm).await
}

#[tauri::command]
fn get_algorithm_input_status(algorithm: Algorithm<'_>) -> CommandResult<AlgorithmInputStatus> {
    let server = algorithm
        .server
        .lock()
        .expect("algorithm server mutex poisoned");
    Ok(algorithm_status(server.as_ref(), false))
}

#[tauri::command]
fn get_algorithm_input_token(algorithm: Algorithm<'_>) -> Option<String> {
    algorithm
        .server
        .lock()
        .expect("algorithm server mutex poisoned")
        .as_ref()
        .map(|server| server.token().to_string())
}

async fn stop_algorithm_server(algorithm: &AlgorithmInput) -> CommandResult<()> {
    let handle = algorithm
        .server
        .lock()
        .expect("algorithm server mutex poisoned")
        .take();
    match handle {
        Some(handle) => handle.shutdown().await.map_err(|error| error.to_string()),
        None => Ok(()),
    }
}

async fn shutdown_host(algorithm: &AlgorithmInput, service: &ControlService) -> CommandResult<()> {
    let stop_result = stop_algorithm_server(algorithm).await;
    let disconnect_result = service.disconnect().map_err(to_command_error);
    stop_result.and(disconnect_result)
}

fn algorithm_status(server: Option<&ServerHandle>, include_token: bool) -> AlgorithmInputStatus {
    let Some(server) = server else {
        return AlgorithmInputStatus {
            running: false,
            listen: None,
            token: None,
            client: None,
            last_error: None,
        };
    };
    let status = server.status();
    AlgorithmInputStatus {
        running: true,
        listen: Some(server.local_addr().to_string()),
        token: include_token.then(|| server.token().to_string()),
        client: status.client.map(Into::into),
        last_error: status.last_error,
    }
}

fn algorithm_listen(lan: bool, port: Option<u16>) -> CommandResult<SocketAddr> {
    let port = port.unwrap_or(ALGORITHM_PORT);
    if port == 0 {
        return Err("algorithm input port must be between 1 and 65535".into());
    }
    Ok(SocketAddr::new(
        IpAddr::V4(if lan {
            Ipv4Addr::UNSPECIFIED
        } else {
            Ipv4Addr::LOCALHOST
        }),
        port,
    ))
}

#[tauri::command]
fn get_transport_status(service: Service<'_>) -> TransportStatus {
    service.transport_status()
}

/// A channel as the panel sees it: the shared calibration plus its coupling.
/// Kept out of `MotorChannel` so the algorithm protocol's welcome is unchanged.
#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct PanelChannel {
    #[serde(flatten)]
    channel: MotorChannel,
    #[serde(skip_serializing_if = "Option::is_none")]
    coupling: Option<ChannelCoupling>,
}

fn panel_channels(service: &ControlService) -> Vec<PanelChannel> {
    service
        .channels()
        .into_iter()
        .map(|channel| PanelChannel {
            coupling: service.coupling_of(channel.id),
            channel,
        })
        .collect()
}

#[tauri::command]
fn get_motor_channels(service: Service<'_>) -> Vec<PanelChannel> {
    panel_channels(&service)
}

#[tauri::command]
fn set_motor_target(
    service: Service<'_>,
    motor_id: usize,
    logical_value: f32,
) -> CommandResult<RuntimeState> {
    service
        .set_motor_target(motor_id, logical_value)
        .map_err(to_command_error)
}

#[tauri::command]
fn set_all_targets(service: Service<'_>, logical_values: Vec<f32>) -> CommandResult<RuntimeState> {
    service
        .set_all_targets(&logical_values)
        .map_err(to_command_error)
}

/// Releases the manual override on one motor, or on all motors when `motor_id` is null.
#[tauri::command]
fn release_manual(service: Service<'_>, motor_id: Option<usize>) -> CommandResult<RuntimeState> {
    service.release_manual(motor_id).map_err(to_command_error)
}

#[tauri::command]
fn center_all(service: Service<'_>) -> CommandResult<RuntimeState> {
    service.center_all().map_err(to_command_error)
}

#[tauri::command]
fn get_library(service: Service<'_>) -> CommandResult<LibrarySummary> {
    service.library_summary().map_err(to_command_error)
}

#[tauri::command]
fn apply_pose(service: Service<'_>, name: String) -> CommandResult<RuntimeState> {
    service.apply_pose(&name).map_err(to_command_error)
}

#[tauri::command]
fn save_pose(service: Service<'_>, name: String) -> CommandResult<LibrarySummary> {
    service.save_pose(&name).map_err(to_command_error)
}

#[tauri::command]
fn play_sequence(service: Service<'_>, name: String) -> CommandResult<RuntimeState> {
    service.play_sequence(&name).map_err(to_command_error)
}

#[tauri::command]
fn stop_playback(service: Service<'_>) -> CommandResult<RuntimeState> {
    service.stop_playback().map_err(to_command_error)
}

#[tauri::command]
fn get_runtime_state(service: Service<'_>) -> RuntimeState {
    service.runtime_state()
}

#[tauri::command]
fn get_last_frame(service: Service<'_>) -> Option<UdpControlFrame> {
    service.last_frame()
}

fn init_tracing() {
    use tracing_subscriber::{fmt, EnvFilter};

    let filter = EnvFilter::try_from_default_env().unwrap_or_else(|_| EnvFilter::new("info"));
    fmt().with_env_filter(filter).compact().init();
}

fn main() {
    init_tracing();

    let app = tauri::Builder::default()
        .setup(|app| {
            let log_root = app.path().app_local_data_dir()?.join("logs");
            let config_dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("../config");
            let config_path = config_dir.join("face.toml");
            let config = face_control::load_config(&config_path)?;
            info!(
                "loaded {} (sha256 {}), logs under {}",
                config_path.display(),
                &config.sha256[..12],
                log_root.display()
            );
            app.manage(Arc::new(ControlService::new(config, config_dir, log_root)?));
            app.manage(AlgorithmInput::default());
            Ok(())
        })
        .invoke_handler(tauri::generate_handler![
            connect_pi,
            disconnect_pi,
            start_algorithm_input,
            stop_algorithm_input,
            get_algorithm_input_status,
            get_algorithm_input_token,
            get_transport_status,
            get_motor_channels,
            set_motor_target,
            set_all_targets,
            release_manual,
            center_all,
            get_library,
            apply_pose,
            save_pose,
            play_sequence,
            stop_playback,
            get_runtime_state,
            get_last_frame,
        ])
        .build(tauri::generate_context!())
        .expect("failed to build tauri application");
    app.run(|app, event| {
        let tauri::RunEvent::ExitRequested { api, .. } = event else {
            return;
        };
        let algorithm = app.state::<AlgorithmInput>();
        if algorithm
            .exiting
            .compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire)
            .is_err()
        {
            return;
        }

        api.prevent_exit();
        let app = app.clone();
        tauri::async_runtime::spawn(async move {
            let algorithm = app.state::<AlgorithmInput>();
            let service = app.state::<Arc<ControlService>>();
            let _operation = algorithm.operation.lock().await;
            if let Err(error) = shutdown_host(&algorithm, &service).await {
                warn!("failed to shut down control host during exit: {error}");
            }
            app.exit(0);
        });
    });
}

#[cfg(test)]
mod tests {
    use std::net::{TcpStream, UdpSocket};
    use std::sync::mpsc;
    use std::thread;

    use super::*;

    #[test]
    fn algorithm_listen_requires_a_real_port_and_explicitly_maps_lan() {
        assert!(algorithm_listen(false, Some(0)).is_err());
        assert_eq!(
            algorithm_listen(false, Some(7001)).unwrap(),
            "127.0.0.1:7001".parse().unwrap()
        );
        assert_eq!(
            algorithm_listen(true, None).unwrap(),
            "0.0.0.0:7000".parse().unwrap()
        );
    }

    #[test]
    fn panel_channels_carry_couplings_without_changing_other_fields() {
        let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("..");
        let config = face_control::load_config(&root.join("config/face.toml")).unwrap();
        let logs = tempfile::tempdir().unwrap();
        let service = ControlService::new(config, root.join("config"), logs.path().into()).unwrap();
        let channels = serde_json::to_value(panel_channels(&service)).unwrap();

        assert_eq!(channels[0]["name"], "eyebrow_right_inner");
        assert!(channels[0].get("coupling").is_none());
        assert_eq!(channels[27]["coupling"]["role"], "follower");
        assert_eq!(channels[27]["coupling"]["partner"], 26);
        assert_eq!(channels[27]["coupling"]["mode"], "mirror_normalized");
        assert_eq!(channels[25]["coupling"]["role"], "master");
        assert_eq!(channels[25]["coupling"]["masterMinLogical"], 198.0);
        assert_eq!(channels[25]["coupling"]["masterMaxLogical"], 220.0);
        assert_eq!(channels[32]["minLogical"], 160.0);
    }

    #[tokio::test]
    async fn host_shutdown_stops_algorithm_input_and_sends_bye() {
        let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("..");
        let config = face_control::load_config(&root.join("config/face.toml")).unwrap();
        let hash = config.sha256.clone();
        let logs = tempfile::tempdir().unwrap();
        let service =
            Arc::new(ControlService::new(config, root.join("config"), logs.path().into()).unwrap());
        let (pi, bye) = fake_pi(hash);
        service.connect(&pi.to_string()).unwrap();

        let algorithm = AlgorithmInput::default();
        let handle = face_control_server::start(
            Arc::clone(&service),
            ServerConfig {
                listen: "127.0.0.1:0".parse().unwrap(),
                algorithm_timeout: ALGORITHM_TIMEOUT,
            },
        )
        .await
        .unwrap();
        let listen = handle.local_addr();
        *algorithm.server.lock().unwrap() = Some(handle);

        shutdown_host(&algorithm, &service).await.unwrap();

        bye.recv_timeout(Duration::from_secs(1)).unwrap();
        assert!(!service.transport_status().connected);
        assert!(algorithm.server.lock().unwrap().is_none());
        assert!(TcpStream::connect(listen).is_err());
    }

    fn fake_pi(config_hash: String) -> (SocketAddr, mpsc::Receiver<()>) {
        let socket = UdpSocket::bind("127.0.0.1:0").unwrap();
        let address = socket.local_addr().unwrap();
        let (bye_tx, bye_rx) = mpsc::channel();
        thread::spawn(move || {
            let mut buffer = [0u8; 8192];
            let (length, host) = socket.recv_from(&mut buffer).unwrap();
            assert_eq!(&buffer[..length], br#"{"type":"hello"}"#);
            let welcome = serde_json::json!({
                "type": "welcome",
                "accepted": true,
                "configHash": config_hash,
            });
            socket
                .send_to(welcome.to_string().as_bytes(), host)
                .unwrap();
            loop {
                let (length, _) = socket.recv_from(&mut buffer).unwrap();
                if &buffer[..length] == br#"{"type":"bye"}"# {
                    bye_tx.send(()).unwrap();
                    break;
                }
            }
        });
        (address, bye_rx)
    }
}
