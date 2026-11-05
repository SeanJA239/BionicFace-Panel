//! Headless host for the control core: runs a pose or sequence against the Pi
//! with the same logging as the panel, then disconnects.

use std::path::PathBuf;
use std::thread;
use std::time::Duration;

use anyhow::{ensure, Result};
use clap::{Parser, Subcommand};
use face_control::{ControlService, RuntimeState};

const POLL: Duration = Duration::from_millis(50);

#[derive(Parser)]
#[command(about)]
struct Cli {
    /// Pi executor address, e.g. 192.168.1.50:6000
    #[arg(long)]
    pi: String,
    /// Calibration file; poses.toml and sequences.toml are read from its directory.
    #[arg(long, default_value = "config/face.toml")]
    config: PathBuf,
    /// Root directory for session logs.
    #[arg(long, default_value = "logs")]
    logs: PathBuf,
    #[command(subcommand)]
    command: Command,
}

#[derive(Subcommand)]
enum Command {
    /// Play a sequence from sequences.toml until it finishes.
    Play { sequence: String },
    /// Move to a pose from poses.toml (or "neutral") and hold it.
    Pose {
        name: String,
        /// Seconds to hold the pose once reached.
        #[arg(long, default_value_t = 1.0)]
        hold: f32,
    },
}

fn settled(state: &RuntimeState) -> bool {
    state.current_applied == state.target_applied
}

fn wait_until(service: &ControlService, done: impl Fn(&RuntimeState) -> bool) {
    while !done(&service.runtime_state()) {
        thread::sleep(POLL);
    }
}

fn main() -> Result<()> {
    tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env().unwrap_or_else(|_| "info".into()),
        )
        .compact()
        .init();
    let cli = Cli::parse();

    let config = face_control::load_config(&cli.config)?;
    let library_dir = cli.config.parent().map(PathBuf::from).unwrap_or_default();
    let service = ControlService::new(config, library_dir, cli.logs)?;

    // Validate names before connecting so a typo doesn't open an empty log session.
    let library = service.library_summary()?;
    match &cli.command {
        Command::Play { sequence } => ensure!(
            library.sequences.iter().any(|s| &s.name == sequence),
            "unknown sequence {sequence:?}"
        ),
        Command::Pose { name, .. } => {
            ensure!(library.poses.contains(name), "unknown pose {name:?}")
        }
    }

    service.connect(&cli.pi)?;

    let result = match cli.command {
        Command::Play { sequence } => service.play_sequence(&sequence).map(|state| {
            let duration = state.playback.map_or(0.0, |p| p.duration_s);
            println!("playing {sequence} ({duration:.1}s)");
            wait_until(&service, |s| s.playback.is_none() && settled(s));
        }),
        Command::Pose { name, hold } => service.apply_pose(&name).map(|_| {
            wait_until(&service, settled);
            println!("reached {name}, holding {hold:.1}s");
            thread::sleep(Duration::from_secs_f32(hold));
        }),
    };

    let session = service.runtime_state().session;
    service.disconnect()?;
    if let Some(session) = session {
        println!("session log: {}", session.dir.display());
    }
    result
}
