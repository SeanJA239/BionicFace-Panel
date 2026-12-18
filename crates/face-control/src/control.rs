//! Control loop: source claims -> arbitrated logical targets -> rate-limited
//! interpolation -> UDP frames at 100 Hz.

use std::collections::{BTreeMap, BTreeSet};
use std::net::{SocketAddr, UdpSocket};
use std::path::PathBuf;
use std::sync::{Arc, Mutex, MutexGuard};
use std::thread;
use std::time::{Duration, Instant, SystemTime};

use anyhow::{ensure, Context, Result};
use serde::Serialize;
use tracing::{info, warn};

use crate::arbiter::Arbiter;
use crate::config::{FaceConfig, MotorChannel, MOTOR_COUNT};
use crate::library::{self, Library, LibrarySummary, Sequence};
use crate::protocol::{goodbye, handshake, Source, UdpControlFrame};
use crate::session_log::{
    AlgorithmReleaseReason, Event, FrameRecord, SessionInfo, SessionLog, StopReason,
};

const HEARTBEAT_HZ: u64 = 100;
const MAX_STEP_PER_TICK_DEG: f32 = 2.0;

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct RuntimeState {
    pub endpoint: Option<String>,
    pub heartbeat_hz: u64,
    pub disabled_motor_ids: Vec<usize>,
    /// Source driving each motor; `None` holds the last target.
    pub owners: Vec<Option<Source>>,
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
    manual_overrides: BTreeSet<usize>,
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
    arbiter: Arbiter,
    owners: Vec<Option<Source>>,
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
            arbiter: Arbiter::new(),
            owners: vec![None; MOTOR_COUNT],
            playback: None,
            last_frame: None,
        }
    }

    /// Recomputes targets from the arbiter. Unclaimed motors keep their target.
    fn resolve(&mut self) {
        for motor_id in 0..MOTOR_COUNT {
            let winner = self.arbiter.winner(motor_id);
            self.owners[motor_id] = winner.map(|(source, _)| source);
            if let Some((_, logical)) = winner {
                let channel = &self.channels[motor_id];
                self.target_logical[motor_id] = channel.clamp_logical(logical);
                self.target_applied[motor_id] = channel.logical_to_applied(logical);
            }
        }
    }

    /// Overrides one motor until released; playback keeps driving the others.
    fn set_manual_target(&mut self, motor_id: usize, logical: f32) -> Result<()> {
        ensure!(motor_id < MOTOR_COUNT, "motor_id {motor_id} out of range");
        let started = !self.arbiter.is_claimed(Source::Manual, motor_id);
        if started {
            self.log_events(&[self.manual_event(motor_id, true)])?;
        }

        if let Some(playback) = &mut self.playback {
            if playback.sequence.channels().contains(&motor_id) {
                playback.manual_overrides.insert(motor_id);
            }
        }
        self.arbiter.claim(Source::Manual, motor_id, logical);
        self.resolve();
        Ok(())
    }

    /// Whole-face manual command: stops playback and claims every motor.
    fn set_manual_targets(&mut self, logical: &[f32]) -> Result<()> {
        self.set_manual_targets_with_event(logical, None)
    }

    fn set_manual_targets_with_event(
        &mut self,
        logical: &[f32],
        additional_event: Option<Event>,
    ) -> Result<()> {
        ensure!(
            logical.len() == MOTOR_COUNT,
            "expected {MOTOR_COUNT} logical values, got {}",
            logical.len()
        );
        let mut events = Vec::new();
        if let Some(event) = self.playback_stop_event(StopReason::ManualInput) {
            events.push(event);
        }
        for motor_id in 0..logical.len() {
            if !self.arbiter.is_claimed(Source::Manual, motor_id) {
                events.push(self.manual_event(motor_id, true));
            }
        }
        events.extend(additional_event);
        self.log_events(&events)?;

        self.clear_playback();
        for (motor_id, &value) in logical.iter().enumerate() {
            self.arbiter.claim(Source::Manual, motor_id, value);
        }
        self.resolve();
        Ok(())
    }

    /// Hands motors back to playback, or lets them hold if nothing else claims them.
    fn release_manual(&mut self, motor_id: Option<usize>) -> Result<()> {
        let released: Vec<usize> = match motor_id {
            Some(id) => {
                ensure!(id < MOTOR_COUNT, "motor_id {id} out of range");
                if self.arbiter.is_claimed(Source::Manual, id) {
                    vec![id]
                } else {
                    Vec::new()
                }
            }
            None => (0..MOTOR_COUNT)
                .filter(|&id| self.arbiter.is_claimed(Source::Manual, id))
                .collect(),
        };
        let events: Vec<Event> = released
            .iter()
            .map(|&id| self.manual_event(id, false))
            .collect();
        self.log_events(&events)?;

        match motor_id {
            Some(id) => self.arbiter.release(Source::Manual, id),
            None => self.arbiter.release_all(Source::Manual),
        }
        self.resolve();
        Ok(())
    }

    fn manual_event(&self, motor_id: usize, started: bool) -> Event {
        let channel = &self.channels[motor_id];
        if started {
            Event::ManualOverrideStarted {
                motor_id,
                motor_name: channel.name.clone(),
            }
        } else {
            Event::ManualOverrideReleased {
                motor_id,
                motor_name: channel.name.clone(),
            }
        }
    }

    fn set_algorithm_targets(&mut self, targets: [Option<f32>; MOTOR_COUNT]) {
        self.arbiter.replace_all(Source::Algorithm, targets);
        self.resolve();
    }

    fn release_algorithm(&mut self, reason: AlgorithmReleaseReason) -> Result<()> {
        let log_result = self.log_events(&[Event::AlgorithmReleased { reason }]);
        self.arbiter.release_all(Source::Algorithm);
        self.resolve();
        log_result
    }

    fn log_event(&self, event: Event) -> Result<()> {
        self.log_events(&[event])
    }

    fn log_events(&self, events: &[Event]) -> Result<()> {
        if events.is_empty() {
            return Ok(());
        }
        if let Some(link) = &self.link {
            link.log
                .lock()
                .expect("session log mutex poisoned")
                .events(events, SystemTime::now(), Instant::now())?;
        }
        Ok(())
    }

    /// Starting a sequence takes its motors back from manual overrides.
    fn start_playback(&mut self, sequence: Sequence, now: Instant) -> Result<()> {
        ensure!(
            self.link.is_some(),
            "connect to the Pi before playing a sequence"
        );
        let released_manual: Vec<usize> = sequence
            .channels()
            .iter()
            .copied()
            .filter(|&id| self.arbiter.is_claimed(Source::Manual, id))
            .collect();
        let mut events = Vec::new();
        if let Some(event) = self.playback_stop_event(StopReason::Requested) {
            events.push(event);
        }
        events.extend(
            released_manual
                .iter()
                .map(|&id| self.manual_event(id, false)),
        );
        events.push(Event::PlaybackStarted {
            sequence: sequence.name.clone(),
        });
        self.log_events(&events)?;

        self.clear_playback();
        for motor_id in released_manual {
            self.arbiter.release(Source::Manual, motor_id);
        }
        self.playback = Some(Playback {
            sequence,
            started: now,
            manual_overrides: BTreeSet::new(),
        });
        Ok(())
    }

    fn stop_playback(&mut self, reason: StopReason) -> Result<()> {
        let Some(event) = self.playback_stop_event(reason) else {
            return Ok(());
        };
        self.log_events(&[event])?;
        self.clear_playback();
        Ok(())
    }

    fn playback_stop_event(&self, reason: StopReason) -> Option<Event> {
        self.playback
            .as_ref()
            .map(|playback| Event::PlaybackStopped {
                sequence: playback.sequence.name.clone(),
                reason,
                manual_overrides: self.manual_override_names(&playback.manual_overrides),
            })
    }

    fn clear_playback(&mut self) {
        self.playback = None;
        self.arbiter.release_all(Source::Playback);
        self.resolve();
    }

    fn manual_override_names(&self, ids: &BTreeSet<usize>) -> Vec<String> {
        ids.iter()
            .map(|&id| self.channels[id].name.clone())
            .collect()
    }

    /// Ends the current session and returns the endpoint it was linked to.
    fn close_link(&mut self) -> Result<Option<SocketAddr>> {
        if self.link.is_none() {
            return Ok(None);
        }
        let mut events = Vec::new();
        if let Some(event) = self.playback_stop_event(StopReason::Disconnected) {
            events.push(event);
        }
        events.push(Event::Disconnected);
        self.log_events(&events)?;
        self.clear_playback();
        Ok(self.link.take().map(|link| link.endpoint))
    }

    /// Feeds the playback claims for `at`; on completion applies the last
    /// keyframe and releases the motors, which then hold that pose.
    fn advance_playback(&mut self, at: Instant) -> Result<()> {
        let Some(playback) = &self.playback else {
            return Ok(());
        };
        let elapsed_s = at.saturating_duration_since(playback.started).as_secs_f32();
        let sample = playback.sequence.sample(elapsed_s);
        let finished = sample.is_none();
        let targets = sample.unwrap_or_else(|| playback.sequence.final_targets().to_vec());
        let channels = playback.sequence.channels().to_vec();
        let finished_event = finished.then(|| Event::PlaybackFinished {
            sequence: playback.sequence.name.clone(),
            manual_overrides: self.manual_override_names(&playback.manual_overrides),
        });
        if let Some(event) = finished_event {
            self.log_events(&[event])?;
        }

        for &motor_id in &channels {
            self.arbiter
                .claim(Source::Playback, motor_id, targets[motor_id]);
        }
        self.resolve();

        if finished {
            self.clear_playback();
        }
        Ok(())
    }

    /// Advances playback and interpolation by one heartbeat. Everything is
    /// paused while disconnected so motion resumes from the last position sent.
    fn tick(&mut self, now: SystemTime, at: Instant) -> Result<Option<Tick>> {
        let Some(link) = &self.link else {
            return Ok(None);
        };
        let (endpoint, log) = (link.endpoint, Arc::clone(&link.log));

        self.advance_playback(at)?;
        for (current, target) in self.current_applied.iter_mut().zip(&self.target_applied) {
            *current = step_towards(*current, *target);
        }
        self.frame_seq += 1;
        let frame = UdpControlFrame::new(self.frame_seq, self.current_applied.clone(), now)?;
        self.last_frame = Some(frame.clone());
        Ok(Some(Tick {
            endpoint,
            log,
            record: FrameRecord {
                frame,
                at,
                target_logical: self.target_logical.clone(),
                owners: self.owners.clone(),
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
            owners: self.owners.clone(),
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

    /// SHA-256 of the exact `face.toml` bytes loaded by this service.
    pub fn config_sha256(&self) -> &str {
        &self.config.sha256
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

    /// Releases the manual override on one motor, or on all motors for `None`.
    pub fn release_manual(&self, motor_id: Option<usize>) -> Result<RuntimeState> {
        let mut state = self.lock();
        state.release_manual(motor_id)?;
        Ok(state.runtime_state())
    }

    /// Records that an authenticated algorithm client has connected.
    pub fn algorithm_connected(&self, client_id: &str) -> Result<()> {
        ensure!(
            !client_id.is_empty() && client_id.len() <= 64,
            "algorithm client_id must contain 1..64 ASCII characters"
        );
        ensure!(
            client_id
                .bytes()
                .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_' | b'.')),
            "algorithm client_id may only contain ASCII letters, digits, '-', '_' and '.'"
        );
        self.lock().log_event(Event::AlgorithmConnected {
            client_id: client_id.to_string(),
        })
    }

    /// Atomically replaces every normalized target held by the algorithm source.
    ///
    /// Motor names come from `face.toml`; omitted motors are released. Every
    /// target is validated before any control state changes.
    pub fn set_algorithm_targets(
        &self,
        normalized: &BTreeMap<String, f32>,
    ) -> Result<RuntimeState> {
        self.algorithm_snapshot(normalized, MotorChannel::logical_from_normalized)
    }

    /// Accepts calibrated output setpoints, including the offset exactly once.
    pub fn set_algorithm_angles(&self, angles: &BTreeMap<String, f32>) -> Result<RuntimeState> {
        self.algorithm_snapshot(angles, |channel, angle| {
            ensure!(channel.enabled, "motor {:?} is disabled", channel.name);
            ensure!(
                (channel.min_applied..=channel.max_applied).contains(&angle),
                "motor {:?} angle {angle} outside {}..{}",
                channel.name,
                channel.min_applied,
                channel.max_applied
            );
            Ok(angle - channel.offset)
        })
    }

    fn algorithm_snapshot(
        &self,
        values: &BTreeMap<String, f32>,
        to_logical: impl Fn(&MotorChannel, f32) -> Result<f32>,
    ) -> Result<RuntimeState> {
        let mut targets = [None; MOTOR_COUNT];
        for (name, &value) in values {
            let channel = self
                .config
                .channels
                .iter()
                .find(|channel| channel.name == *name)
                .with_context(|| format!("unknown motor {name:?}"))?;
            targets[channel.id] = Some(to_logical(channel, value)?);
        }

        let mut state = self.lock();
        state.set_algorithm_targets(targets);
        Ok(state.runtime_state())
    }

    /// Releases every algorithm target and records why it was released.
    pub fn release_algorithm(&self, reason: AlgorithmReleaseReason) -> Result<RuntimeState> {
        let mut state = self.lock();
        state.release_algorithm(reason)?;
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
        state.set_manual_targets_with_event(
            pose,
            Some(Event::PoseApplied {
                name: name.to_string(),
            }),
        )?;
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
    use std::collections::BTreeMap;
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
        event_values(session_dir)
            .into_iter()
            .map(|value| value["event"].as_str().unwrap().to_string())
            .collect()
    }

    fn event_values(session_dir: &Path) -> Vec<serde_json::Value> {
        std::fs::read_to_string(session_dir.join("events.jsonl"))
            .unwrap()
            .lines()
            .map(|line| serde_json::from_str(line).unwrap())
            .collect()
    }

    /// Moves motors 0 and 1 from neutral (85) to 105 over 1 s.
    fn raise_sequence() -> Sequence {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(
            dir.path().join("poses.toml"),
            "[poses.up]\nmotor_00 = 105.0\nmotor_01 = 105.0\n",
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

    fn tick_at(state: &mut InnerState, start: Instant, s: f32) -> FrameRecord {
        let at = start + Duration::from_secs_f32(s);
        state.tick(SystemTime::now(), at).unwrap().unwrap().record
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
        assert!(state.release_manual(Some(MOTOR_COUNT)).is_err());
    }

    #[test]
    fn playback_requires_connection() {
        let mut state = InnerState::new(channels());
        let result = state.start_playback(raise_sequence(), Instant::now());
        assert!(result.is_err());
    }

    #[test]
    fn playback_drives_its_motors_then_holds_final_pose() {
        let (mut state, _dir) = connected_state();
        let start = Instant::now();
        state.start_playback(raise_sequence(), start).unwrap();

        let record = tick_at(&mut state, start, 0.5);
        assert_eq!(record.target_logical[..2], [95.0, 95.0]);
        assert_eq!(
            record.owners[..3],
            [Some(Source::Playback), Some(Source::Playback), None]
        );

        let record = tick_at(&mut state, start, 1.0);
        assert_eq!(record.target_logical[..2], [105.0, 105.0]);
        assert_eq!(record.owners[..2], [None, None]);
        assert!(state.playback.is_none());
        assert_eq!(
            events(&session_dir(&state)),
            ["playbackStarted", "playbackFinished"]
        );
    }

    #[test]
    fn slider_overrides_one_motor_while_playback_continues() {
        let (mut state, _dir) = connected_state();
        let dir = session_dir(&state);
        let start = Instant::now();
        state.start_playback(raise_sequence(), start).unwrap();
        state.set_manual_target(0, 70.0).unwrap();
        state.set_manual_target(0, 71.0).unwrap();

        let record = tick_at(&mut state, start, 0.5);
        assert_eq!(
            record.owners[..2],
            [Some(Source::Manual), Some(Source::Playback)]
        );
        assert_eq!(record.target_logical[..2], [71.0, 95.0]);

        // Releasing hands the motor back to the running sequence.
        state.release_manual(Some(0)).unwrap();
        let record = tick_at(&mut state, start, 0.75);
        assert_eq!(record.owners[0], Some(Source::Playback));
        assert_eq!(record.target_logical[0], 100.0);

        tick_at(&mut state, start, 1.0);
        let values = event_values(&dir);
        assert_eq!(
            values
                .iter()
                .map(|value| value["event"].as_str().unwrap())
                .collect::<Vec<_>>(),
            [
                "playbackStarted",
                "manualOverrideStarted",
                "manualOverrideReleased",
                "playbackFinished"
            ]
        );
        assert_eq!(
            values[3]["manualOverrides"],
            serde_json::json!(["motor_00"])
        );
    }

    #[test]
    fn starting_playback_takes_its_motors_from_manual_only() {
        let (mut state, _dir) = connected_state();
        state.set_manual_target(0, 70.0).unwrap();
        state.set_manual_target(5, 70.0).unwrap();
        let start = Instant::now();
        state.start_playback(raise_sequence(), start).unwrap();

        let record = tick_at(&mut state, start, 0.5);
        assert_eq!(record.owners[0], Some(Source::Playback));
        assert_eq!(record.owners[5], Some(Source::Manual));
        assert_eq!(record.target_logical[5], 70.0);
    }

    #[test]
    fn whole_face_command_stops_playback() {
        let (mut state, _dir) = connected_state();
        let dir = session_dir(&state);
        let start = Instant::now();
        state.start_playback(raise_sequence(), start).unwrap();
        tick_at(&mut state, start, 0.5);

        let neutral: Vec<f32> = state.channels.iter().map(|c| c.neutral_logical).collect();
        state.set_manual_targets(&neutral).unwrap();
        assert!(state.playback.is_none());
        assert_eq!(state.owners, vec![Some(Source::Manual); MOTOR_COUNT]);
        assert_eq!(state.target_logical[0], 85.0);

        state.close_link().unwrap();
        let names = events(&dir);
        assert_eq!(&names[..2], ["playbackStarted", "playbackStopped"]);
        assert_eq!(
            names
                .iter()
                .filter(|event| event.as_str() == "manualOverrideStarted")
                .count(),
            MOTOR_COUNT
        );
        assert_eq!(names.last().unwrap(), "disconnected");
    }

    #[test]
    fn released_motors_hold_their_last_target() {
        let mut state = InnerState::new(channels());
        state.set_manual_target(0, 70.0).unwrap();
        state.release_manual(None).unwrap();
        assert_eq!(state.owners[0], None);
        assert_eq!(state.target_logical[0], 70.0);
    }

    #[test]
    fn source_priority_falls_back_from_manual_to_playback_to_algorithm() {
        let (mut state, _dir) = connected_state();
        let mut algorithm = [None; MOTOR_COUNT];
        algorithm[0] = Some(110.0);
        state.set_algorithm_targets(algorithm);

        let start = Instant::now();
        state.start_playback(raise_sequence(), start).unwrap();
        state.set_manual_target(0, 70.0).unwrap();
        assert_eq!(
            tick_at(&mut state, start, 0.5).owners[0],
            Some(Source::Manual)
        );

        state.release_manual(Some(0)).unwrap();
        assert_eq!(
            tick_at(&mut state, start, 0.75).owners[0],
            Some(Source::Playback)
        );

        let record = tick_at(&mut state, start, 1.0);
        assert_eq!(record.owners[0], Some(Source::Algorithm));
        assert_eq!(record.target_logical[0], 110.0);
    }

    #[test]
    fn algorithm_snapshot_validation_is_atomic() {
        let dir = tempfile::tempdir().unwrap();
        let config = FaceConfig {
            channels: channels(),
            sha256: "0".repeat(64),
            text: String::new(),
        };
        let service = ControlService::new(config, dir.path().into(), dir.path().into()).unwrap();

        assert!(service.algorithm_connected("").is_err());
        assert!(service.algorithm_connected("contains spaces").is_err());
        assert!(service.algorithm_connected(&"a".repeat(65)).is_err());

        let valid = BTreeMap::from([("motor_00".to_string(), 0.5)]);
        let state = service.set_algorithm_targets(&valid).unwrap();
        assert_eq!(state.owners[0], Some(Source::Algorithm));
        assert_eq!(state.target_logical[0], 100.0);

        let invalid =
            BTreeMap::from([("motor_01".to_string(), -0.5), ("unknown".to_string(), 0.0)]);
        assert!(service.set_algorithm_targets(&invalid).is_err());
        let state = service.runtime_state();
        assert_eq!(state.owners[0], Some(Source::Algorithm));
        assert_eq!(state.owners[1], None);

        let state = service.set_algorithm_targets(&BTreeMap::new()).unwrap();
        assert_eq!(state.owners[0], None);
        assert_eq!(state.target_logical[0], 100.0);
    }

    #[test]
    fn algorithm_lifecycle_is_recorded_without_logging_every_target() {
        let (mut state, _dir) = connected_state();
        let dir = session_dir(&state);
        state
            .log_event(Event::AlgorithmConnected {
                client_id: "model-a".into(),
            })
            .unwrap();
        let mut targets = [None; MOTOR_COUNT];
        targets[0] = Some(100.0);
        state.set_algorithm_targets(targets);
        state
            .release_algorithm(AlgorithmReleaseReason::TimedOut)
            .unwrap();

        let values = event_values(&dir);
        assert_eq!(values.len(), 2);
        assert_eq!(values[0]["event"], "algorithmConnected");
        assert_eq!(values[0]["clientId"], "model-a");
        assert_eq!(values[1]["event"], "algorithmReleased");
        assert_eq!(values[1]["reason"], "timedOut");
    }
}
