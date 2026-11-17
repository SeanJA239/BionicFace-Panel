//! One log directory per connection:
//!
//! ```text
//! <root>/<session id>/
//!   session.json   metadata (endpoint, config hash, start time)
//!   face.toml      calibration snapshot in effect for this session
//!   frames.jsonl   one record per sent frame, with the source owning each motor
//!   frames.csv     same records, flat columns for analysis tools
//!   events.jsonl   pose / playback / disconnect events
//! ```
//!
//! `monotonicNs` counts from session start and never jumps, unlike wall-clock
//! timestamps; use it to measure intervals within a session.

use std::fs::File;
use std::io::{BufWriter, Write};
use std::net::SocketAddr;
use std::path::{Path, PathBuf};
use std::time::{Instant, SystemTime};

use anyhow::{Context, Result};
use chrono::{DateTime, Utc};
use serde::Serialize;

use crate::config::{FaceConfig, MOTOR_COUNT};
use crate::protocol::{rfc3339, Source, UdpControlFrame};

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SessionInfo {
    pub id: String,
    pub dir: PathBuf,
}

#[derive(Debug, Clone, Serialize)]
#[serde(
    tag = "event",
    rename_all = "camelCase",
    rename_all_fields = "camelCase"
)]
pub enum Event {
    PoseApplied {
        name: String,
    },
    PlaybackStarted {
        sequence: String,
    },
    PlaybackFinished {
        sequence: String,
        manual_overrides: Vec<String>,
    },
    PlaybackStopped {
        sequence: String,
        reason: StopReason,
        manual_overrides: Vec<String>,
    },
    AlgorithmConnected {
        client_id: String,
    },
    AlgorithmReleased {
        reason: AlgorithmReleaseReason,
    },
    ManualOverrideStarted {
        motor_id: usize,
        motor_name: String,
    },
    ManualOverrideReleased {
        motor_id: usize,
        motor_name: String,
    },
    Disconnected,
}

/// Why an algorithm source released all of its motor claims.
#[derive(Debug, Clone, Copy, Serialize)]
#[serde(rename_all = "camelCase")]
pub enum AlgorithmReleaseReason {
    ClientRelease,
    Disconnected,
    TimedOut,
    ServerStopped,
}

#[derive(Debug, Clone, Copy, Serialize)]
#[serde(rename_all = "camelCase")]
pub enum StopReason {
    /// The operator applied a pose or centered all motors.
    ManualInput,
    Requested,
    Disconnected,
}

/// Everything logged for one sent frame.
pub struct FrameRecord {
    pub frame: UdpControlFrame,
    pub at: Instant,
    pub target_logical: Vec<f32>,
    /// Source driving each motor; `None` holds the last target.
    pub owners: Vec<Option<Source>>,
}

pub struct SessionLog {
    info: SessionInfo,
    started: Instant,
    frames_jsonl: BufWriter<File>,
    frames_csv: csv::Writer<File>,
    events: BufWriter<File>,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct SessionMeta<'a> {
    session_id: &'a str,
    started_at: String,
    endpoint: SocketAddr,
    config_sha256: &'a str,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct FrameLine<'a> {
    frame_id: u64,
    timestamp_ns: u128,
    timestamp_rfc3339: &'a str,
    monotonic_ns: u128,
    applied: &'a [f32],
    target_logical: &'a [f32],
    owners: &'a [Option<Source>],
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct EventLine<'a> {
    timestamp_rfc3339: String,
    monotonic_ns: u128,
    #[serde(flatten)]
    event: &'a Event,
}

impl SessionLog {
    pub fn create(
        root: &Path,
        endpoint: SocketAddr,
        config: &FaceConfig,
        now: SystemTime,
        started: Instant,
    ) -> Result<Self> {
        let id = DateTime::<Utc>::from(now)
            .format("%Y%m%dT%H%M%S%.3fZ")
            .to_string();
        let dir = root.join(&id);
        std::fs::create_dir_all(root)?;
        std::fs::create_dir(&dir)
            .with_context(|| format!("failed to create session dir {}", dir.display()))?;

        let meta = SessionMeta {
            session_id: &id,
            started_at: rfc3339(now),
            endpoint,
            config_sha256: &config.sha256,
        };
        std::fs::write(dir.join("session.json"), serde_json::to_vec_pretty(&meta)?)?;
        std::fs::write(dir.join("face.toml"), &config.text)?;

        let create = |name: &str| {
            let path = dir.join(name);
            File::create(&path).with_context(|| format!("failed to create {}", path.display()))
        };
        let mut frames_csv = csv::Writer::from_writer(create("frames.csv")?);
        let mut header: Vec<String> = [
            "frame_id",
            "timestamp_ns",
            "timestamp_rfc3339",
            "monotonic_ns",
        ]
        .map(String::from)
        .into();
        header.extend((0..MOTOR_COUNT).map(|i| format!("applied_{i:02}")));
        header.extend((0..MOTOR_COUNT).map(|i| format!("target_{i:02}")));
        header.extend((0..MOTOR_COUNT).map(|i| format!("owner_{i:02}")));
        frames_csv.write_record(header)?;

        Ok(Self {
            frames_jsonl: BufWriter::new(create("frames.jsonl")?),
            events: BufWriter::new(create("events.jsonl")?),
            frames_csv,
            started,
            info: SessionInfo { id, dir },
        })
    }

    pub fn info(&self) -> &SessionInfo {
        &self.info
    }

    fn monotonic_ns(&self, at: Instant) -> u128 {
        at.saturating_duration_since(self.started).as_nanos()
    }

    pub fn frame(&mut self, record: &FrameRecord) -> Result<()> {
        let frame = &record.frame;
        let line = FrameLine {
            frame_id: frame.frame_id,
            timestamp_ns: frame.timestamp_ns,
            timestamp_rfc3339: &frame.timestamp_rfc3339,
            monotonic_ns: self.monotonic_ns(record.at),
            applied: &frame.angles,
            target_logical: &record.target_logical,
            owners: &record.owners,
        };
        serde_json::to_writer(&mut self.frames_jsonl, &line)?;
        self.frames_jsonl.write_all(b"\n")?;
        self.frames_jsonl.flush()?;

        let mut row = vec![
            line.frame_id.to_string(),
            line.timestamp_ns.to_string(),
            line.timestamp_rfc3339.to_string(),
            line.monotonic_ns.to_string(),
        ];
        row.extend(line.applied.iter().map(|v| format!("{v:.4}")));
        row.extend(line.target_logical.iter().map(|v| format!("{v:.4}")));
        row.extend(line.owners.iter().map(|owner| match owner {
            Some(source) => source.name().to_string(),
            None => String::new(),
        }));
        self.frames_csv.write_record(row)?;
        self.frames_csv.flush()?;
        Ok(())
    }

    /// Writes related events with one file write and flush.
    pub fn events(&mut self, events: &[Event], now: SystemTime, at: Instant) -> Result<()> {
        let timestamp_rfc3339 = rfc3339(now);
        let monotonic_ns = self.monotonic_ns(at);
        let mut encoded = Vec::new();
        for event in events {
            let line = EventLine {
                timestamp_rfc3339: timestamp_rfc3339.clone(),
                monotonic_ns,
                event,
            };
            serde_json::to_writer(&mut encoded, &line)?;
            encoded.push(b'\n');
        }
        self.events.write_all(&encoded)?;
        self.events.flush()?;
        Ok(())
    }
}
