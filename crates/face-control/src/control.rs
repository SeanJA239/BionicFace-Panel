//! Control loop: logical targets -> rate-limited interpolation -> UDP frames at 100 Hz.

use std::net::{SocketAddr, UdpSocket};
use std::path::PathBuf;
use std::sync::{Arc, Mutex, MutexGuard};
use std::thread;
use std::time::{Duration, Instant, SystemTime};

use anyhow::{ensure, Context, Result};
use serde::Serialize;
use tracing::{info, warn};

use crate::config::{FaceConfig, MotorChannel, MOTOR_COUNT};
use crate::library::{self, Library, LibrarySummary, Sequence};
use crate::protocol::{goodbye, handshake, Source, UdpControlFrame};
use crate::session_log::{Event, FrameRecord, SessionInfo, SessionLog, StopReason};

const HEARTBEAT_HZ: u64 = 100;
const MAX_STEP_PER_TICK_DEG: f32 = 2.0;

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct RuntimeState {
    pub endpoint: Option<String>,
    pub heartbeat_hz: u64,
    pub disabled_motor_ids: Vec<usize>,
    pub source: Source,
    pub playback: Option<PlaybackStatus>,
    pub session: Option<SessionInfo>,
    pub target_logical: Vec<f32>,
    pub target_applied: Vec<f32>,
    pub current_applied: Vec<f32>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PlaybackStatus {
    pub sequence: String,
    pub elapsed_s: f32,
    pub duration_s: f32,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct TransportStatus {
    pub connected: bool,
    pub endpoint: Option<String>,
    pub heartbeat_hz: u64,
}

type SharedLog = Arc<Mutex<SessionLog>>;

/// A connected Pi and the log session that records everything sent to it.
struct Link {
    endpoint: SocketAddr,
    log: SharedLog,
}

struct Playback {
    sequence: Sequence,
    started: Instant,
}

/// What the heartbeat thread sends and logs after a tick.
struct Tick {
    endpoint: SocketAddr,
    log: SharedLog,
    record: FrameRecord,
}

struct InnerState {
    frame_seq: u64,
    channels: Vec<MotorChannel>,
    link: Option<Link>,
    playback: Option<Playback>,
    target_logical: Vec<f32>,
    target_applied: Vec<f32>,
    current_applied: Vec<f32>,
    last_frame: Option<UdpControlFrame>,
}

impl InnerState {
    fn new(channels: Vec<MotorChannel>) -> Self {
        let neutral_applied: Vec<f32> = channels.iter().map(|c| c.neutral_applied).collect();
        Self {
            frame_seq: 0,
            target_logical: channels.iter().map(|c| c.neutral_logical).collect(),
            target_applied: neutral_applied.clone(),
            current_applied: neutral_applied,
            channels,
            link: None,
            playback: None,
            last_frame: None,
        }
    }

    fn write_target(&mut self, motor_id: usize, logical: f32) {
        let channel = &self.channels[motor_id];
        self.target_logical[motor_id] = channel.normalized_logical(logical);
        self.target_applied[motor_id] = channel.logical_to_applied(logical);
    }

    fn write_targets(&mut self, logical: &[f32]) {
        for (motor_id, &value) in logical.iter().enumerate() {
            self.write_target(motor_id, value);
        }
    }

    /// Operator input always wins: it interrupts any running playback.
    fn set_manual_target(&mut self, motor_id: usize, logical: f32) -> Result<()> {
        ensure!(motor_id < MOTOR_COUNT, "motor_id {motor_id} out of range");
        self.stop_playback(StopReason::ManualInput)?;
        self.write_target(motor_id, logical);
        Ok(())
    }

    fn set_manual_targets(&mut self, logical: &[f32]) -> Result<()> {
        ensure!(
            logical.len() == MOTOR_COUNT,
            "expected {MOTOR_COUNT} logical values, got {}",
            logical.len()
        );
        self.stop_playback(StopReason::ManualInput)?;
        self.write_targets(logical);
        Ok(())
    }

    fn log_event(&self, event: Event) -> Result<()> {
        if let Some(link) = &self.link {
            link.log.lock().expect("session log mutex poisoned").event(
                &event,
                SystemTime::now(),
                Instant::now(),
            )?;
        }
        Ok(())
    }

    fn start_playback(&mut self, sequence: Sequence, now: Instant) -> Result<()> {
        ensure!(
            self.link.is_some(),
            "connect to the Pi before playing a sequence"
        );
        self.stop_playback(StopReason::Requested)?;
        self.log_event(Event::PlaybackStarted {
            sequence: sequence.name.clone(),
        })?;
        self.playback = Some(Playback {
            sequence,
            started: now,
        });
        Ok(())
    }

    fn stop_playback(&mut self, reason: StopReason) -> Result<()> {
        match self.playback.take() {
            Some(playback) => self.log_event(Event::PlaybackStopped {
                sequence: playback.sequence.name,
                reason,
            }),
            None => Ok(()),
        }
    }

    /// Ends the current session and returns the endpoint it was linked to.
    fn close_link(&mut self) -> Result<Option<SocketAddr>> {
        if self.link.is_none() {
            return Ok(None);
        }
        self.stop_playback(StopReason::Disconnected)?;
        self.log_event(Event::Disconnected)?;
        Ok(self.link.take().map(|link| link.endpoint))
    }

    fn source(&self) -> Source {
        match self.playback {
            Some(_) => Source::Playback,
            None => Source::Manual,
        }
    }

    /// Advances playback and interpolation by one heartbeat. Everything is
    /// paused while disconnected so motion resumes from the last position sent.
    fn tick(&mut self, now: SystemTime, at: Instant) -> Result<Option<Tick>> {
        let Some(link) = &self.link else {
            return Ok(None);
        };
        let (endpoint, log) = (link.endpoint, Arc::clone(&link.log));

        if let Some(playback) = &self.playback {
            let elapsed_s = at.saturating_duration_since(playback.started).as_secs_f32();
            match playback.sequence.sample(elapsed_s) {
                Some(targets) => self.write_targets(&targets),
                None => {
                    let finished = self.playback.take().expect("checked above");
                    self.write_targets(finished.sequence.final_targets());
                    self.log_event(Event::PlaybackFinished {
                        sequence: finished.sequence.name,
                    })?;
                }
            }
        }

        for (current, target) in self.current_applied.iter_mut().zip(&self.target_applied) {
            *current = step_towards(*current, *target);
        }
        self.frame_seq += 1;
        let frame = UdpControlFrame::new(
            self.frame_seq,
            self.source(),
            self.current_applied.clone(),
            now,
        )?;
        self.last_frame = Some(frame.clone());
        Ok(Some(Tick {
            endpoint,
            log,
            record: FrameRecord {
                frame,
                at,
                target_logical: self.target_logical.clone(),
            },
        }))
    }

    fn runtime_state(&self) -> RuntimeState {
        RuntimeState {
            endpoint: self.link.as_ref().map(|link| link.endpoint.to_string()),
            heartbeat_hz: HEARTBEAT_HZ,
            disabled_motor_ids: self
                .channels
                .iter()
                .filter(|channel| !channel.enabled)
                .map(|channel| channel.id)
                .collect(),
            source: self.source(),
            playback: self.playback.as_ref().map(|playback| PlaybackStatus {
                sequence: playback.sequence.name.clone(),
                elapsed_s: playback.started.elapsed().as_secs_f32(),
                duration_s: playback.sequence.duration_s(),
            }),
            session: self.link.as_ref().map(|link| {
                link.log
                    .lock()
                    .expect("session log mutex poisoned")
                    .info()
                    .clone()
            }),
            target_logical: self.target_logical.clone(),
            target_applied: self.target_applied.clone(),
            current_applied: self.current_applied.clone(),
        }
    }

    fn transport_status(&self) -> TransportStatus {
        let endpoint = self.link.as_ref().map(|link| link.endpoint.to_string());
        TransportStatus {
            connected: endpoint.is_some(),
            endpoint,
            heartbeat_hz: HEARTBEAT_HZ,
        }
    }
}

pub struct ControlService {
    state: Arc<Mutex<InnerState>>,
    /// Shared with the heartbeat thread: the Pi only accepts frames from the
    /// address that completed the handshake.
    socket: Arc<UdpSocket>,
    config: FaceConfig,
    /// Holds `poses.toml` and `sequences.toml` next to `face.toml`.
    library_dir: PathBuf,
    log_root: PathBuf,
}

impl ControlService {
    pub fn new(config: FaceConfig, library_dir: PathBuf, log_root: PathBuf) -> Result<Self> {
        let socket = Arc::new(UdpSocket::bind("0.0.0.0:0").context("failed to bind UDP socket")?);
        let state = Arc::new(Mutex::new(InnerState::new(config.channels.clone())));

        let loop_state = Arc::clone(&state);
        let loop_socket = Arc::clone(&socket);
        thread::Builder::new()
            .name("udp-heartbeat".into())
            .spawn(move || run_heartbeat(&loop_state, &loop_socket))
            .context("failed to spawn heartbeat thread")?;

        Ok(Self {
            state,
            socket,
            config,
            library_dir,
            log_root,
        })
    }

    fn lock(&self) -> MutexGuard<'_, InnerState> {
        self.state.lock().expect("control state mutex poisoned")
    }

    fn library(&self) -> Result<Library> {
        Library::load(&self.library_dir, &self.config.channels)
    }

    pub fn connect(&self, endpoint: &str) -> Result<TransportStatus> {
        let endpoint: SocketAddr = endpoint
            .parse()
            .with_context(|| format!("invalid UDP endpoint: {endpoint}"))?;
        handshake(&self.socket, endpoint, &self.config.sha256)?;
        let log = SessionLog::create(
            &self.log_root,
            endpoint,
            &self.config,
            SystemTime::now(),
            Instant::now(),
        )?;
        info!(
            "connected to {endpoint}, logging to {}",
            log.info().dir.display()
        );

        let mut state = self.lock();
        let previous = state.close_link()?;
        state.link = Some(Link {
            endpoint,
            log: Arc::new(Mutex::new(log)),
        });
        let status = state.transport_status();
        drop(state);
        if let Some(previous) = previous.filter(|previous| *previous != endpoint) {
            self.say_goodbye(previous);
        }
        Ok(status)
    }

    pub fn disconnect(&self) -> Result<()> {
        let previous = self.lock().close_link()?;
        if let Some(previous) = previous {
            self.say_goodbye(previous);
        }
        Ok(())
    }

    /// A lost bye is harmless: the Pi watchdog ends the session shortly after
    /// frames stop, so failure is reported but does not fail the disconnect.
    fn say_goodbye(&self, endpoint: SocketAddr) {
        if let Err(error) = goodbye(&self.socket, endpoint) {
            warn!("failed to send bye to {endpoint}: {error}");
        }
    }

    pub fn transport_status(&self) -> TransportStatus {
        self.lock().transport_status()
    }

    pub fn channels(&self) -> Vec<MotorChannel> {
        self.config.channels.clone()
    }

    pub fn set_motor_target(&self, motor_id: usize, logical: f32) -> Result<RuntimeState> {
        let mut state = self.lock();
        state.set_manual_target(motor_id, logical)?;
        Ok(state.runtime_state())
    }

    pub fn set_all_targets(&self, logical_values: &[f32]) -> Result<RuntimeState> {
        let mut state = self.lock();
        state.set_manual_targets(logical_values)?;
        Ok(state.runtime_state())
    }

    pub fn center_all(&self) -> Result<RuntimeState> {
        self.apply_pose(library::NEUTRAL)
    }

    pub fn library_summary(&self) -> Result<LibrarySummary> {
        Ok(self.library()?.summary())
    }

    pub fn apply_pose(&self, name: &str) -> Result<RuntimeState> {
        let library = self.library()?;
        let pose = library.pose(name)?;
        let mut state = self.lock();
        state.set_manual_targets(pose)?;
        state.log_event(Event::PoseApplied {
            name: name.to_string(),
        })?;
        Ok(state.runtime_state())
    }

    pub fn save_pose(&self, name: &str) -> Result<LibrarySummary> {
        let logical = self.lock().target_logical.clone();
        library::save_pose(&self.library_dir, &self.config.channels, name, &logical)?;
        self.library_summary()
    }

    pub fn play_sequence(&self, name: &str) -> Result<RuntimeState> {
        let sequence = self.library()?.sequence(name)?;
        let mut state = self.lock();
        state.start_playback(sequence, Instant::now())?;
        Ok(state.runtime_state())
    }

    pub fn stop_playback(&self) -> Result<RuntimeState> {
        let mut state = self.lock();
        state.stop_playback(StopReason::Requested)?;
        Ok(state.runtime_state())
    }

    pub fn runtime_state(&self) -> RuntimeState {
        self.lock().runtime_state()
    }

    pub fn last_frame(&self) -> Option<UdpControlFrame> {
        self.lock().last_frame.clone()
    }
}

fn step_towards(current: f32, target: f32) -> f32 {
    let delta = target - current;
    if delta.abs() <= MAX_STEP_PER_TICK_DEG {
        target
    } else {
        current + delta.signum() * MAX_STEP_PER_TICK_DEG
    }
}

/// Fixed-rate control loop. Frames are built under the state lock, then sent
/// and logged outside it, in strict `frame_id` order.
fn run_heartbeat(state: &Mutex<InnerState>, socket: &UdpSocket) {
    let period = Duration::from_nanos(1_000_000_000 / HEARTBEAT_HZ);
    let mut next_tick = Instant::now();
    loop {
        next_tick += period;
        let now = Instant::now();
        if next_tick > now {
            thread::sleep(next_tick - now);
        } else {
            // Fell behind (e.g. system sleep): skip missed ticks instead of bursting.
            next_tick = now;
        }

        let tick = state
            .lock()
            .expect("control state mutex poisoned")
            .tick(SystemTime::now(), Instant::now());
        let tick = match tick {
            Ok(Some(tick)) => tick,
            Ok(None) => continue,
            Err(error) => {
                warn!("heartbeat tick failed: {error:#}");
                continue;
            }
        };

        let payload =
            serde_json::to_vec(&tick.record.frame).expect("UdpControlFrame is always serializable");
        if let Err(error) = socket.send_to(&payload, tick.endpoint) {
            warn!("failed to send UDP frame to {}: {error}", tick.endpoint);
            continue;
        }
        let logged = tick
            .log
            .lock()
            .expect("session log mutex poisoned")
            .frame(&tick.record);
        if let Err(error) = logged {
            warn!(
                "failed to log frame {}: {error:#}",
                tick.record.frame.frame_id
            );
        }
    }
}

#[cfg(test)]
mod tests {
    use std::path::{Path, PathBuf};

    use super::*;
    use crate::config::tests::channel;

    fn channels() -> Vec<MotorChannel> {
        (0..MOTOR_COUNT).map(channel).collect()
    }

    /// State linked to a log session in a temp dir; keep the dir alive.
    fn connected_state() -> (InnerState, tempfile::TempDir) {
        let dir = tempfile::tempdir().unwrap();
        let config = FaceConfig {
            channels: channels(),
            sha256: "0".repeat(64),
            text: String::new(),
        };
        let log = SessionLog::create(
            dir.path(),
            "127.0.0.1:6000".parse().unwrap(),
            &config,
            SystemTime::now(),
            Instant::now(),
        )
        .unwrap();
        let mut state = InnerState::new(config.channels);
        state.link = Some(Link {
            endpoint: "127.0.0.1:6000".parse().unwrap(),
            log: Arc::new(Mutex::new(log)),
        });
        (state, dir)
    }

    fn session_dir(state: &InnerState) -> PathBuf {
        let link = state.link.as_ref().unwrap();
        let dir = link.log.lock().unwrap().info().dir.clone();
        dir
    }

    fn events(session_dir: &Path) -> Vec<String> {
        std::fs::read_to_string(session_dir.join("events.jsonl"))
            .unwrap()
            .lines()
            .map(|line| {
                let value: serde_json::Value = serde_json::from_str(line).unwrap();
                value["event"].as_str().unwrap().to_string()
            })
            .collect()
    }

    /// Two-keyframe sequence moving motor 0 from neutral (85) to 105 in 1 s.
    fn raise_sequence() -> Sequence {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(
            dir.path().join("poses.toml"),
            "[poses.up]\nmotor_00 = 105.0\n",
        )
        .unwrap();
        std::fs::write(
            dir.path().join("sequences.toml"),
            "[[sequences]]\nname = \"raise\"\n\
             keyframes = [{ at = 0, pose = \"neutral\" }, { at = 1, pose = \"up\" }]\n",
        )
        .unwrap();
        Library::load(dir.path(), &channels())
            .unwrap()
            .sequence("raise")
            .unwrap()
    }

    #[test]
    fn step_towards_is_rate_limited() {
        assert_eq!(step_towards(90.0, 100.0), 92.0);
        assert_eq!(step_towards(90.0, 80.0), 88.0);
        assert_eq!(step_towards(90.0, 91.5), 91.5);
    }

    #[test]
    fn tick_is_idle_while_disconnected() {
        let mut state = InnerState::new(channels());
        state.set_manual_target(0, 115.0).unwrap();
        let tick = state.tick(SystemTime::now(), Instant::now()).unwrap();
        assert!(tick.is_none());
        assert_eq!(state.current_applied[0], 90.0);
        assert_eq!(state.frame_seq, 0);
    }

    #[test]
    fn tick_interpolates_with_monotonic_frame_ids() {
        let (mut state, _dir) = connected_state();
        state.set_manual_target(0, 115.0).unwrap();

        let ids: Vec<u64> = (0..20)
            .map(|_| {
                let tick = state.tick(SystemTime::now(), Instant::now()).unwrap();
                tick.unwrap().record.frame.frame_id
            })
            .collect();
        assert_eq!(ids, (1..=20).collect::<Vec<_>>());
        // 90 -> 120 at 2 deg/tick settles after 15 ticks.
        assert_eq!(state.current_applied[0], 120.0);
        assert_eq!(state.last_frame.as_ref().unwrap().angles[0], 120.0);
    }

    #[test]
    fn manual_target_rejects_unknown_motor() {
        let mut state = InnerState::new(channels());
        assert!(state.set_manual_target(MOTOR_COUNT, 90.0).is_err());
    }

    #[test]
    fn playback_requires_connection() {
        let mut state = InnerState::new(channels());
        let result = state.start_playback(raise_sequence(), Instant::now());
        assert!(result.is_err());
    }

    #[test]
    fn playback_drives_targets_then_holds_final_pose() {
        let (mut state, _dir) = connected_state();
        let start = Instant::now();
        state.start_playback(raise_sequence(), start).unwrap();

        let tick = |state: &mut InnerState, s: f32| {
            let at = start + Duration::from_secs_f32(s);
            state.tick(SystemTime::now(), at).unwrap().unwrap().record
        };
        let record = tick(&mut state, 0.5);
        assert_eq!(record.frame.source, Source::Playback);
        assert_eq!(record.target_logical[0], 95.0);

        let record = tick(&mut state, 1.0);
        assert_eq!(record.frame.source, Source::Manual);
        assert_eq!(record.target_logical[0], 105.0);
        assert!(state.playback.is_none());
        assert_eq!(
            events(&session_dir(&state)),
            ["playbackStarted", "playbackFinished"]
        );
    }

    #[test]
    fn manual_input_interrupts_playback() {
        let (mut state, _dir) = connected_state();
        let dir = session_dir(&state);
        let result = state.start_playback(raise_sequence(), Instant::now());
        result.unwrap();
        state.set_manual_target(3, 100.0).unwrap();
        assert!(state.playback.is_none());
        state.close_link().unwrap();
        assert_eq!(
            events(&dir),
            ["playbackStarted", "playbackStopped", "disconnected"]
        );
    }
}
