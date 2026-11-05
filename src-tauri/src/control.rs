use std::fs::{File, OpenOptions};
use std::io::{BufWriter, Write};
use std::net::{SocketAddr, UdpSocket};
use std::path::Path;
use std::sync::{Arc, Mutex, MutexGuard};
use std::thread;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use anyhow::{anyhow, bail, Context, Result};
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use tracing::{info, warn};

const MOTOR_COUNT: usize = 32;
const HEARTBEAT_HZ: u64 = 100;
const MAX_STEP_PER_TICK_DEG: f32 = 2.0;
const CONFIG_PATH: &str = "config/motor_config.json";

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct MotorChannel {
    pub id: usize,
    pub name: String,
    pub board: usize,
    pub channel: usize,
    pub board_address: u16,
    pub min_applied: f32,
    pub max_applied: f32,
    pub offset: f32,
    pub min_logical: f32,
    pub max_logical: f32,
    pub neutral_applied: f32,
    pub neutral_logical: f32,
    pub enabled: bool,
}

impl MotorChannel {
    fn logical_to_applied(&self, logical: f32) -> f32 {
        if !self.enabled {
            return self.neutral_applied;
        }
        (self.normalized_logical(logical) + self.offset).clamp(self.min_applied, self.max_applied)
    }

    fn normalized_logical(&self, logical: f32) -> f32 {
        if !self.enabled {
            self.neutral_logical
        } else {
            logical.clamp(self.min_logical, self.max_logical)
        }
    }
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
struct ConfigFile {
    channels: Vec<MotorChannel>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct RuntimeState {
    pub endpoint: Option<String>,
    pub heartbeat_hz: u64,
    pub disabled_motor_ids: Vec<usize>,
    pub target_logical: Vec<f32>,
    pub target_applied: Vec<f32>,
    pub current_applied: Vec<f32>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct UdpControlFrame {
    pub frame_id: u64,
    pub timestamp_ns: u128,
    pub timestamp_rfc3339: String,
    pub source: &'static str,
    pub angles: Vec<f32>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct TransportStatus {
    pub connected: bool,
    pub endpoint: Option<String>,
    pub heartbeat_hz: u64,
}

struct FrameLogger {
    jsonl: BufWriter<File>,
    csv: csv::Writer<File>,
}

impl FrameLogger {
    fn new(dir: &Path) -> Result<Self> {
        std::fs::create_dir_all(dir)
            .with_context(|| format!("failed to create log dir {}", dir.display()))?;

        let open = |name: &str| {
            let path = dir.join(name);
            OpenOptions::new()
                .create(true)
                .append(true)
                .open(&path)
                .with_context(|| format!("failed to open log {}", path.display()))
        };
        let jsonl = open("udp_frames.jsonl")?;
        let csv_file = open("udp_frames.csv")?;
        let csv_is_empty = csv_file.metadata()?.len() == 0;

        let mut csv = csv::WriterBuilder::new()
            .has_headers(false)
            .from_writer(csv_file);
        if csv_is_empty {
            let mut header = vec![
                "frame_id".to_string(),
                "timestamp_ns".to_string(),
                "timestamp_rfc3339".to_string(),
                "source".to_string(),
            ];
            header.extend((0..MOTOR_COUNT).map(|index| format!("motor_{index:02}")));
            csv.write_record(header)?;
            csv.flush()?;
        }

        Ok(Self {
            jsonl: BufWriter::new(jsonl),
            csv,
        })
    }

    fn append(&mut self, frame: &UdpControlFrame, encoded: &[u8]) -> Result<()> {
        self.jsonl.write_all(encoded)?;
        self.jsonl.write_all(b"\n")?;
        self.jsonl.flush()?;

        let mut row = Vec::with_capacity(4 + frame.angles.len());
        row.push(frame.frame_id.to_string());
        row.push(frame.timestamp_ns.to_string());
        row.push(frame.timestamp_rfc3339.clone());
        row.push(frame.source.to_string());
        row.extend(frame.angles.iter().map(|value| format!("{value:.4}")));
        self.csv.write_record(row)?;
        self.csv.flush()?;
        Ok(())
    }
}

struct InnerState {
    frame_seq: u64,
    channels: Vec<MotorChannel>,
    endpoint: Option<SocketAddr>,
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
            endpoint: None,
            last_frame: None,
        }
    }

    fn set_target(&mut self, motor_id: usize, logical: f32) -> Result<()> {
        let channel = self
            .channels
            .get(motor_id)
            .ok_or_else(|| anyhow!("motor_id {motor_id} out of range"))?;
        self.target_logical[motor_id] = channel.normalized_logical(logical);
        self.target_applied[motor_id] = channel.logical_to_applied(logical);
        Ok(())
    }

    /// Advances interpolation by one heartbeat and returns the frame to send.
    /// Interpolation is paused while disconnected so motion resumes from the
    /// last position actually sent.
    fn tick(&mut self, now: SystemTime) -> Result<Option<(SocketAddr, UdpControlFrame)>> {
        let Some(endpoint) = self.endpoint else {
            return Ok(None);
        };
        for (current, target) in self.current_applied.iter_mut().zip(&self.target_applied) {
            *current = step_towards(*current, *target);
        }
        self.frame_seq += 1;
        let frame = build_frame(
            self.frame_seq,
            "udp-heartbeat",
            self.current_applied.clone(),
            now,
        )?;
        self.last_frame = Some(frame.clone());
        Ok(Some((endpoint, frame)))
    }

    fn runtime_state(&self) -> RuntimeState {
        RuntimeState {
            endpoint: self.endpoint.map(|value| value.to_string()),
            heartbeat_hz: HEARTBEAT_HZ,
            disabled_motor_ids: self
                .channels
                .iter()
                .filter(|channel| !channel.enabled)
                .map(|channel| channel.id)
                .collect(),
            target_logical: self.target_logical.clone(),
            target_applied: self.target_applied.clone(),
            current_applied: self.current_applied.clone(),
        }
    }

    fn transport_status(&self) -> TransportStatus {
        TransportStatus {
            connected: self.endpoint.is_some(),
            endpoint: self.endpoint.map(|value| value.to_string()),
            heartbeat_hz: HEARTBEAT_HZ,
        }
    }
}

pub struct ControlService {
    state: Arc<Mutex<InnerState>>,
}

impl ControlService {
    pub fn new(log_dir: &Path, app_dir: &Path) -> Result<Self> {
        let logger = FrameLogger::new(log_dir)?;
        let channels = normalize_channels(load_config(app_dir)?.channels)?;
        let socket = UdpSocket::bind("0.0.0.0:0").context("failed to bind UDP socket")?;
        let state = Arc::new(Mutex::new(InnerState::new(channels)));

        let loop_state = Arc::clone(&state);
        thread::Builder::new()
            .name("udp-heartbeat".into())
            .spawn(move || run_heartbeat(&loop_state, &socket, logger))
            .context("failed to spawn heartbeat thread")?;

        Ok(Self { state })
    }

    fn lock(&self) -> MutexGuard<'_, InnerState> {
        self.state.lock().expect("control state mutex poisoned")
    }

    pub fn connect(&self, endpoint: &str) -> Result<TransportStatus> {
        let endpoint: SocketAddr = endpoint
            .parse()
            .with_context(|| format!("invalid UDP endpoint: {endpoint}"))?;
        let mut state = self.lock();
        state.endpoint = Some(endpoint);
        info!("UDP executor connected to {endpoint}");
        Ok(state.transport_status())
    }

    pub fn disconnect(&self) {
        self.lock().endpoint = None;
    }

    pub fn transport_status(&self) -> TransportStatus {
        self.lock().transport_status()
    }

    pub fn channels(&self) -> Vec<MotorChannel> {
        self.lock().channels.clone()
    }

    pub fn set_motor_target(&self, motor_id: usize, logical: f32) -> Result<RuntimeState> {
        let mut state = self.lock();
        state.set_target(motor_id, logical)?;
        Ok(state.runtime_state())
    }

    pub fn set_all_targets(&self, logical_values: &[f32]) -> Result<RuntimeState> {
        if logical_values.len() != MOTOR_COUNT {
            bail!("logical_values must contain exactly {MOTOR_COUNT} items");
        }
        let mut state = self.lock();
        for (motor_id, &logical) in logical_values.iter().enumerate() {
            state.set_target(motor_id, logical)?;
        }
        Ok(state.runtime_state())
    }

    pub fn center_all(&self) -> RuntimeState {
        let mut state = self.lock();
        let state = &mut *state;
        for (index, channel) in state.channels.iter().enumerate() {
            state.target_logical[index] = channel.neutral_logical;
            state.target_applied[index] = channel.neutral_applied;
        }
        state.runtime_state()
    }

    pub fn runtime_state(&self) -> RuntimeState {
        self.lock().runtime_state()
    }

    pub fn last_frame(&self) -> Option<UdpControlFrame> {
        self.lock().last_frame.clone()
    }
}

fn load_config(app_dir: &Path) -> Result<ConfigFile> {
    let config_path = app_dir.join(CONFIG_PATH);
    let raw = std::fs::read_to_string(&config_path)
        .with_context(|| format!("failed to read motor config {}", config_path.display()))?;
    serde_json::from_str::<ConfigFile>(&raw)
        .with_context(|| format!("failed to parse motor config {}", config_path.display()))
}

fn normalize_channels(channels: Vec<MotorChannel>) -> Result<Vec<MotorChannel>> {
    if channels.len() != MOTOR_COUNT {
        bail!("motor config must contain exactly {MOTOR_COUNT} channels");
    }

    let mut slots = vec![None; MOTOR_COUNT];
    for channel in channels {
        let id = channel.id;
        if id >= MOTOR_COUNT {
            bail!("channel id {id} out of range");
        }
        if channel.min_applied > channel.max_applied {
            bail!("channel {id} has inverted applied range");
        }
        if channel.min_logical > channel.max_logical {
            bail!("channel {id} has inverted logical range");
        }
        if slots[id].is_some() {
            bail!("duplicate channel id {id}");
        }
        slots[id] = Some(channel);
    }

    // 32 unique in-range ids fill every slot, so this cannot fail.
    Ok(slots.into_iter().map(Option::unwrap).collect())
}

fn build_frame(
    frame_id: u64,
    source: &'static str,
    angles: Vec<f32>,
    now: SystemTime,
) -> Result<UdpControlFrame> {
    let timestamp_ns = now
        .duration_since(UNIX_EPOCH)
        .context("system clock before UNIX_EPOCH")?
        .as_nanos();
    let timestamp_rfc3339 =
        DateTime::<Utc>::from(now).to_rfc3339_opts(chrono::SecondsFormat::Micros, true);
    Ok(UdpControlFrame {
        frame_id,
        timestamp_ns,
        timestamp_rfc3339,
        source,
        angles,
    })
}

fn step_towards(current: f32, target: f32) -> f32 {
    let delta = target - current;
    if delta.abs() <= MAX_STEP_PER_TICK_DEG {
        target
    } else {
        current + delta.signum() * MAX_STEP_PER_TICK_DEG
    }
}

/// Fixed-rate control loop. Owns the socket and logger so frames are built,
/// sent and logged in strict `frame_id` order.
fn run_heartbeat(state: &Mutex<InnerState>, socket: &UdpSocket, mut logger: FrameLogger) {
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
            .tick(SystemTime::now());
        let (endpoint, frame) = match tick {
            Ok(Some(next)) => next,
            Ok(None) => continue,
            Err(error) => {
                warn!("failed to build UDP frame: {error:#}");
                continue;
            }
        };

        let payload = serde_json::to_vec(&frame).expect("UdpControlFrame is always serializable");
        if let Err(error) = socket.send_to(&payload, endpoint) {
            warn!("failed to send UDP frame to {endpoint}: {error}");
            continue;
        }
        if let Err(error) = logger.append(&frame, &payload) {
            warn!("failed to append UDP frame log: {error:#}");
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn channel(id: usize) -> MotorChannel {
        MotorChannel {
            id,
            name: format!("motor_{id:02}"),
            board: id / 16,
            channel: id % 16,
            board_address: 0x40,
            min_applied: 60.0,
            max_applied: 120.0,
            offset: 5.0,
            min_logical: 55.0,
            max_logical: 115.0,
            neutral_applied: 90.0,
            neutral_logical: 85.0,
            enabled: true,
        }
    }

    fn channels() -> Vec<MotorChannel> {
        (0..MOTOR_COUNT).map(channel).collect()
    }

    #[test]
    fn logical_to_applied_adds_offset_within_limits() {
        let ch = channel(0);
        assert_eq!(ch.logical_to_applied(85.0), 90.0);
        assert_eq!(ch.logical_to_applied(0.0), 60.0);
        assert_eq!(ch.logical_to_applied(500.0), 120.0);
    }

    #[test]
    fn disabled_channel_holds_neutral() {
        let ch = MotorChannel {
            enabled: false,
            ..channel(30)
        };
        assert_eq!(ch.logical_to_applied(110.0), 90.0);
        assert_eq!(ch.normalized_logical(110.0), 85.0);
    }

    #[test]
    fn normalize_channels_orders_by_id() {
        let mut shuffled = channels();
        shuffled.reverse();
        let ids: Vec<usize> = normalize_channels(shuffled)
            .unwrap()
            .iter()
            .map(|c| c.id)
            .collect();
        assert_eq!(ids, (0..MOTOR_COUNT).collect::<Vec<_>>());
    }

    #[test]
    fn normalize_channels_rejects_invalid_configs() {
        let mut duplicate = channels();
        duplicate[1].id = 0;
        assert!(normalize_channels(duplicate).is_err());

        let mut inverted = channels();
        inverted[3].min_applied = 200.0;
        assert!(normalize_channels(inverted).is_err());

        let mut out_of_range = channels();
        out_of_range[31].id = 32;
        assert!(normalize_channels(out_of_range).is_err());

        assert!(normalize_channels(channels()[..31].to_vec()).is_err());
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
        state.set_target(0, 115.0).unwrap();
        assert!(state.tick(SystemTime::now()).unwrap().is_none());
        assert_eq!(state.current_applied[0], 90.0);
        assert_eq!(state.frame_seq, 0);
    }

    #[test]
    fn tick_interpolates_with_monotonic_frame_ids() {
        let mut state = InnerState::new(channels());
        state.endpoint = Some("127.0.0.1:6000".parse().unwrap());
        state.set_target(0, 115.0).unwrap();

        let ids: Vec<u64> = (0..20)
            .map(|_| state.tick(SystemTime::now()).unwrap().unwrap().1.frame_id)
            .collect();
        assert_eq!(ids, (1..=20).collect::<Vec<_>>());
        // 90 -> 120 at 2 deg/tick settles after 15 ticks.
        assert_eq!(state.current_applied[0], 120.0);
        assert_eq!(state.last_frame.unwrap().angles[0], 120.0);
    }

    #[test]
    fn set_target_rejects_unknown_motor() {
        let mut state = InnerState::new(channels());
        assert!(state.set_target(MOTOR_COUNT, 90.0).is_err());
    }
}
