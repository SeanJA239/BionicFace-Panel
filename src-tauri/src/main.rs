mod config;
mod control;

use std::path::Path;

use config::MotorChannel;
use control::{ControlService, RuntimeState, TransportStatus, UdpControlFrame};
use tauri::{Manager, State};
use tracing::info;

type Service<'a> = State<'a, ControlService>;

fn to_command_error(err: anyhow::Error) -> String {
    format!("{err:#}")
}

// Runs off the main thread: the handshake blocks for up to a second.
#[tauri::command(async)]
fn connect_pi(service: Service<'_>, endpoint: String) -> Result<TransportStatus, String> {
    service.connect(&endpoint).map_err(to_command_error)
}

#[tauri::command]
fn disconnect_pi(service: Service<'_>) {
    service.disconnect();
}

#[tauri::command]
fn get_transport_status(service: Service<'_>) -> TransportStatus {
    service.transport_status()
}

#[tauri::command]
fn get_motor_channels(service: Service<'_>) -> Vec<MotorChannel> {
    service.channels()
}

#[tauri::command]
fn set_motor_target(
    service: Service<'_>,
    motor_id: usize,
    logical_value: f32,
) -> Result<RuntimeState, String> {
    service
        .set_motor_target(motor_id, logical_value)
        .map_err(to_command_error)
}

#[tauri::command]
fn set_all_targets(service: Service<'_>, logical_values: Vec<f32>) -> Result<RuntimeState, String> {
    service
        .set_all_targets(&logical_values)
        .map_err(to_command_error)
}

#[tauri::command]
fn center_all(service: Service<'_>) -> RuntimeState {
    service.center_all()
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

    tauri::Builder::default()
        .setup(|app| {
            let log_dir = app.path().app_local_data_dir()?.join("logs");
            let config_path = Path::new(env!("CARGO_MANIFEST_DIR")).join("../config/face.toml");
            let config = config::load(&config_path)?;
            info!(
                "loaded {} (sha256 {})",
                config_path.display(),
                &config.sha256[..12]
            );
            app.manage(ControlService::new(&log_dir, config)?);
            Ok(())
        })
        .invoke_handler(tauri::generate_handler![
            connect_pi,
            disconnect_pi,
            get_transport_status,
            get_motor_channels,
            set_motor_target,
            set_all_targets,
            center_all,
            get_runtime_state,
            get_last_frame,
        ])
        .run(tauri::generate_context!())
        .expect("failed to run tauri application");
}
