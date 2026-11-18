//! Headless host for the control core: runs a pose, sequence, or authenticated
//! algorithm input service with the same logging as the panel.

use std::net::SocketAddr;
use std::path::PathBuf;
use std::sync::Arc;
use std::thread;
use std::time::Duration;

use anyhow::{ensure, Context, Result};
use clap::{Parser, Subcommand};
use face_control::{ControlService, RuntimeState};
use face_control_server::ServerConfig;
use tokio::sync::watch;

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
    /// Run the authenticated algorithm WebSocket service until Ctrl+C.
    Serve {
        /// WebSocket listen address.
        #[arg(long, default_value = "127.0.0.1:7000")]
        listen: SocketAddr,
        /// Permit listening on a non-loopback address for trusted LAN clients.
        #[arg(long)]
        lan: bool,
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

#[tokio::main]
async fn main() -> Result<()> {
    tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env().unwrap_or_else(|_| "info".into()),
        )
        .compact()
        .init();
    let cli = Cli::parse();
    let interrupt = matches!(&cli.command, Command::Serve { .. }).then(install_interrupt_listener);

    let config = face_control::load_config(&cli.config)?;
    let library_dir = cli.config.parent().map(PathBuf::from).unwrap_or_default();
    let service = Arc::new(ControlService::new(config, library_dir, cli.logs)?);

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
        Command::Serve { listen, lan } => validate_listen(*listen, *lan)?,
    }

    if interrupted(interrupt.as_ref()) {
        anyhow::bail!("interrupted before connecting to the Raspberry Pi");
    }
    service.connect(&cli.pi)?;
    if interrupted(interrupt.as_ref()) {
        service.disconnect()?;
        anyhow::bail!("interrupted while connecting to the Raspberry Pi");
    }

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
        Command::Serve { listen, .. } => {
            run_server(Arc::clone(&service), listen, interrupt.unwrap()).await
        }
    };

    let session = service.runtime_state().session;
    service.disconnect()?;
    if let Some(session) = session {
        println!("session log: {}", session.dir.display());
    }
    result
}

async fn run_server(
    service: Arc<ControlService>,
    listen: SocketAddr,
    mut interrupt: watch::Receiver<bool>,
) -> Result<()> {
    let start = face_control_server::start(
        service,
        ServerConfig {
            listen,
            algorithm_timeout: Duration::from_millis(500),
        },
    );
    let handle = tokio::select! {
        result = start => result.context("failed to start algorithm input")?,
        result = wait_for_interrupt(&mut interrupt) => {
            result?;
            anyhow::bail!("interrupted while starting algorithm input");
        }
    };
    println!("algorithm input: ws://{}/v1/control", handle.local_addr());
    println!("token: {}", handle.token());
    println!("press Ctrl+C to stop");

    let wait_result = wait_for_interrupt(&mut interrupt).await;
    let shutdown_result = handle
        .shutdown()
        .await
        .context("failed to stop algorithm input");
    wait_result?;
    shutdown_result
}

fn install_interrupt_listener() -> watch::Receiver<bool> {
    let (sender, receiver) = watch::channel(false);
    tokio::spawn(async move {
        if let Err(error) = tokio::signal::ctrl_c().await {
            eprintln!("failed to listen for Ctrl+C: {error}");
        }
        let _ = sender.send(true);
    });
    receiver
}

fn interrupted(interrupt: Option<&watch::Receiver<bool>>) -> bool {
    interrupt.is_some_and(|interrupt| *interrupt.borrow())
}

async fn wait_for_interrupt(interrupt: &mut watch::Receiver<bool>) -> Result<()> {
    if !*interrupt.borrow() {
        interrupt
            .changed()
            .await
            .context("Ctrl+C listener stopped unexpectedly")?;
    }
    Ok(())
}

fn validate_listen(listen: SocketAddr, lan: bool) -> Result<()> {
    ensure!(
        listen.ip().is_loopback() || lan,
        "non-loopback listen address {listen} requires --lan"
    );
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn non_loopback_listen_requires_explicit_lan_flag() {
        let loopback = "127.0.0.1:7000".parse().unwrap();
        let all_interfaces = "0.0.0.0:7000".parse().unwrap();

        assert!(validate_listen(loopback, false).is_ok());
        assert!(validate_listen(all_interfaces, false).is_err());
        assert!(validate_listen(all_interfaces, true).is_ok());
    }
}
