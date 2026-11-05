use std::path::Path;

use face_control::{
    ControlService, LibrarySummary, MotorChannel, RuntimeState, TransportStatus, UdpControlFrame,
};
use tauri::{Manager, State};
use tracing::info;

type Service<'a> = State<'a, ControlService>;
type CommandResult<T> = Result<T, String>;

fn to_command_error(err: anyhow::Error) -> String {
    format!("{err:#}")
}

// Runs off the main thread: the handshake blocks for up to a second.
#[tauri::command(async)]
fn connect_pi(service: Service<'_>, endpoint: String) -> CommandResult<TransportStatus> {
    service.connect(&endpoint).map_err(to_command_error)
}

#[tauri::command]
fn disconnect_pi(service: Service<'_>) -> CommandResult<()> {
    service.disconnect().map_err(to_command_error)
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

    tauri::Builder::default()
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
            app.manage(ControlService::new(config, config_dir, log_root)?);
            Ok(())
        })
        .invoke_handler(tauri::generate_handler![
            connect_pi,
            disconnect_pi,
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
        .run(tauri::generate_context!())
        .expect("failed to run tauri application");
}
