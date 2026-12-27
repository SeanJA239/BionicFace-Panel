//! Named poses and keyframe sequences, stored next to `face.toml`:
//!
//! - `poses.toml` is written by the app ("Save pose"). Each pose lists the
//!   logical value of every motor that differs from neutral, keyed by motor name.
//! - `sequences.toml` is edited by hand. Each sequence is a list of
//!   `{ at = seconds, pose = "name" }` keyframes, played `repeat` times with
//!   linear interpolation between keyframes.
//!
//! Both files are re-read on every use, so hand edits apply without a restart.

use std::collections::BTreeMap;
use std::io::ErrorKind;
use std::path::Path;

use anyhow::{bail, ensure, Context, Result};
use serde::{Deserialize, Serialize};

use crate::config::MotorChannel;

pub const NEUTRAL: &str = "neutral";
const POSES_FILE: &str = "poses.toml";
const SEQUENCES_FILE: &str = "sequences.toml";
const POSES_HEADER: &str =
    "# Written by BionicFace Panel (\"Save pose\"). Values are logical targets;\n\
# motors not listed stay neutral. Hand edits are kept, comments are not.\n\n";

#[derive(Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct PoseFile {
    #[serde(default)]
    poses: BTreeMap<String, BTreeMap<String, f32>>,
}

#[derive(Default, Deserialize)]
#[serde(deny_unknown_fields)]
struct SequenceFile {
    #[serde(default)]
    sequences: Vec<RawSequence>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RawSequence {
    name: String,
    #[serde(default = "one")]
    repeat: u32,
    keyframes: Vec<RawKeyframe>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RawKeyframe {
    at: f32,
    pose: String,
}

fn one() -> u32 {
    1
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct LibrarySummary {
    pub poses: Vec<String>,
    pub sequences: Vec<SequenceSummary>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SequenceSummary {
    pub name: String,
    pub repeat: u32,
    pub duration_s: f32,
}

#[derive(Debug, Clone)]
pub struct Sequence {
    pub name: String,
    repeat: u32,
    /// `(at seconds, logical targets)`; starts at 0 and strictly increases.
    keyframes: Vec<(f32, Vec<f32>)>,
    /// Motors that differ from neutral in some keyframe; playback drives only these.
    channels: Vec<usize>,
}

impl Sequence {
    fn cycle_s(&self) -> f32 {
        self.keyframes.last().expect("validated non-empty").0
    }

    pub fn channels(&self) -> &[usize] {
        &self.channels
    }

    pub fn duration_s(&self) -> f32 {
        self.cycle_s() * self.repeat as f32
    }

    /// Logical targets of every keyframe, in order.
    pub fn keyframe_targets(&self) -> impl Iterator<Item = &[f32]> {
        self.keyframes.iter().map(|(_, targets)| targets.as_slice())
    }

    /// Logical targets of the last keyframe, held once playback finishes.
    pub fn final_targets(&self) -> &[f32] {
        &self.keyframes.last().expect("validated non-empty").1
    }

    /// Logical targets `elapsed_s` into playback, or `None` once finished.
    pub fn sample(&self, elapsed_s: f32) -> Option<Vec<f32>> {
        if elapsed_s >= self.duration_s() {
            return None;
        }
        let t = elapsed_s % self.cycle_s();
        let next = self.keyframes.partition_point(|(at, _)| *at <= t);
        let (t0, from) = &self.keyframes[next - 1];
        let (t1, to) = &self.keyframes[next];
        let k = (t - t0) / (t1 - t0);
        Some(from.iter().zip(to).map(|(a, b)| a + (b - a) * k).collect())
    }
}

pub struct Library {
    poses: BTreeMap<String, Vec<f32>>,
    sequences: Vec<Sequence>,
}

impl Library {
    pub fn load(dir: &Path, channels: &[MotorChannel]) -> Result<Self> {
        let pose_file: PoseFile = read_toml(&dir.join(POSES_FILE))?;
        let mut poses = BTreeMap::from([(NEUTRAL.to_string(), neutral(channels))]);
        for (name, values) in pose_file.poses {
            ensure!(
                name != NEUTRAL,
                "{POSES_FILE}: pose name {NEUTRAL:?} is reserved"
            );
            let resolved = resolve_pose(channels, &values)
                .with_context(|| format!("{POSES_FILE}: pose {name:?}"))?;
            poses.insert(name, resolved);
        }

        let sequence_file: SequenceFile = read_toml(&dir.join(SEQUENCES_FILE))?;
        let mut sequences = Vec::with_capacity(sequence_file.sequences.len());
        for raw in sequence_file.sequences {
            let sequence = resolve_sequence(&poses, raw)
                .with_context(|| format!("{SEQUENCES_FILE}: invalid sequence"))?;
            ensure!(
                sequences.iter().all(|s: &Sequence| s.name != sequence.name),
                "{SEQUENCES_FILE}: duplicate sequence {:?}",
                sequence.name
            );
            sequences.push(sequence);
        }
        Ok(Self { poses, sequences })
    }

    pub fn pose(&self, name: &str) -> Result<&[f32]> {
        match self.poses.get(name) {
            Some(values) => Ok(values),
            None => bail!("unknown pose {name:?}"),
        }
    }

    pub fn sequence(&self, name: &str) -> Result<Sequence> {
        match self.sequences.iter().find(|s| s.name == name) {
            Some(sequence) => Ok(sequence.clone()),
            None => bail!("unknown sequence {name:?}"),
        }
    }

    pub fn summary(&self) -> LibrarySummary {
        LibrarySummary {
            poses: self.poses.keys().cloned().collect(),
            sequences: self
                .sequences
                .iter()
                .map(|s| SequenceSummary {
                    name: s.name.clone(),
                    repeat: s.repeat,
                    duration_s: s.duration_s(),
                })
                .collect(),
        }
    }
}

/// Saves `logical` as pose `name` in `poses.toml`, replacing a pose of that name.
pub fn save_pose(dir: &Path, channels: &[MotorChannel], name: &str, logical: &[f32]) -> Result<()> {
    let name = name.trim();
    ensure!(!name.is_empty(), "pose name must not be empty");
    ensure!(name != NEUTRAL, "pose name {NEUTRAL:?} is reserved");

    let path = dir.join(POSES_FILE);
    let mut file: PoseFile = read_toml(&path)?;
    let values = channels
        .iter()
        .zip(logical)
        .filter(|(channel, value)| channel.enabled && **value != channel.neutral_logical)
        .map(|(channel, value)| (channel.name.clone(), *value))
        .collect();
    file.poses.insert(name.to_string(), values);
    let text = POSES_HEADER.to_string() + &toml::to_string_pretty(&file)?;
    std::fs::write(&path, text).with_context(|| format!("failed to write {}", path.display()))
}

fn read_toml<T: Default + for<'de> Deserialize<'de>>(path: &Path) -> Result<T> {
    match std::fs::read_to_string(path) {
        Ok(text) => toml::from_str(&text).with_context(|| format!("invalid {}", path.display())),
        Err(error) if error.kind() == ErrorKind::NotFound => Ok(T::default()),
        Err(error) => Err(error).with_context(|| format!("failed to read {}", path.display())),
    }
}

fn neutral(channels: &[MotorChannel]) -> Vec<f32> {
    channels.iter().map(|c| c.neutral_logical).collect()
}

fn resolve_pose(channels: &[MotorChannel], values: &BTreeMap<String, f32>) -> Result<Vec<f32>> {
    let mut resolved = neutral(channels);
    for (motor, &value) in values {
        let Some(channel) = channels.iter().find(|c| &c.name == motor) else {
            bail!("unknown motor {motor:?}");
        };
        ensure!(
            (channel.min_logical..=channel.max_logical).contains(&value),
            "motor {motor:?} value {value} outside logical range {}..{}",
            channel.min_logical,
            channel.max_logical
        );
        resolved[channel.id] = value;
    }
    Ok(resolved)
}

fn resolve_sequence(poses: &BTreeMap<String, Vec<f32>>, raw: RawSequence) -> Result<Sequence> {
    let name = raw.name;
    ensure!(raw.repeat >= 1, "{name:?}: repeat must be at least 1");
    ensure!(
        raw.keyframes.len() >= 2,
        "{name:?}: needs at least two keyframes"
    );
    ensure!(
        raw.keyframes[0].at == 0.0,
        "{name:?}: first keyframe must be at 0"
    );
    ensure!(
        raw.keyframes.windows(2).all(|w| w[0].at < w[1].at),
        "{name:?}: keyframe times must strictly increase"
    );
    let keyframes: Vec<(f32, Vec<f32>)> = raw
        .keyframes
        .into_iter()
        .map(|kf| match poses.get(&kf.pose) {
            Some(values) => Ok((kf.at, values.clone())),
            None => bail!("{name:?}: unknown pose {:?}", kf.pose),
        })
        .collect::<Result<_>>()?;
    let neutral = &poses[NEUTRAL];
    let channels = (0..neutral.len())
        .filter(|&id| {
            keyframes
                .iter()
                .any(|(_, values)| values[id] != neutral[id])
        })
        .collect();
    Ok(Sequence {
        name,
        repeat: raw.repeat,
        keyframes,
        channels,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::{tests::channel, MOTOR_COUNT};

    fn channels() -> Vec<MotorChannel> {
        (0..MOTOR_COUNT).map(channel).collect()
    }

    fn library(poses: &str, sequences: &str) -> Result<Library> {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join(POSES_FILE), poses).unwrap();
        std::fs::write(dir.path().join(SEQUENCES_FILE), sequences).unwrap();
        Library::load(dir.path(), &channels())
    }

    const POSES: &str = "[poses.up]\nmotor_00 = 105.0\n";

    #[test]
    fn missing_files_give_only_neutral() {
        let dir = tempfile::tempdir().unwrap();
        let library = Library::load(dir.path(), &channels()).unwrap();
        assert_eq!(library.summary().poses, vec![NEUTRAL]);
        assert_eq!(library.pose(NEUTRAL).unwrap()[0], 85.0);
    }

    #[test]
    fn sequence_interpolates_and_repeats() {
        let sequences = r#"
            [[sequences]]
            name = "nod"
            repeat = 2
            keyframes = [{ at = 0, pose = "neutral" }, { at = 2, pose = "up" }, { at = 4, pose = "neutral" }]
        "#;
        let nod = library(POSES, sequences).unwrap().sequence("nod").unwrap();
        assert_eq!(nod.duration_s(), 8.0);
        assert_eq!(nod.channels(), [0]);
        let at = |t: f32| nod.sample(t).map(|v| v[0]);
        assert_eq!(at(0.0), Some(85.0));
        assert_eq!(at(1.0), Some(95.0));
        assert_eq!(at(2.0), Some(105.0));
        assert_eq!(at(5.0), Some(95.0));
        assert_eq!(at(8.0), None);
        // Untouched motors stay neutral throughout.
        assert_eq!(nod.sample(3.0).unwrap()[1], 85.0);
    }

    #[test]
    fn rejects_invalid_poses() {
        for poses in [
            "[poses.x]\nno_such_motor = 90.0\n",
            "[poses.x]\nmotor_00 = 500.0\n",
            "[poses.neutral]\nmotor_00 = 90.0\n",
        ] {
            assert!(library(poses, "").is_err(), "{poses}");
        }
    }

    #[test]
    fn rejects_invalid_sequences() {
        let seq =
            |keyframes: &str| format!("[[sequences]]\nname = \"s\"\nkeyframes = [{keyframes}]\n");
        for sequences in [
            seq(r#"{ at = 0, pose = "up" }"#),
            seq(r#"{ at = 1, pose = "up" }, { at = 2, pose = "neutral" }"#),
            seq(r#"{ at = 0, pose = "up" }, { at = 0, pose = "neutral" }"#),
            seq(r#"{ at = 0, pose = "up" }, { at = 1, pose = "missing" }"#),
            seq(r#"{ at = 0, pose = "up" }, { at = 1, pose = "neutral" }"#).repeat(2),
        ] {
            assert!(library(POSES, &sequences).is_err(), "{sequences}");
        }
    }

    #[test]
    fn save_pose_stores_only_non_neutral_enabled_motors_and_round_trips() {
        let dir = tempfile::tempdir().unwrap();
        let mut channels = channels();
        channels[2].enabled = false;
        let mut logical = neutral(&channels);
        logical[0] = 100.0;
        logical[2] = 100.0;

        save_pose(dir.path(), &channels, "smile", &logical).unwrap();
        let text = std::fs::read_to_string(dir.path().join(POSES_FILE)).unwrap();
        assert!(text.contains("motor_00 = 100.0"), "{text}");
        assert!(!text.contains("motor_02"), "{text}");

        let library = Library::load(dir.path(), &channels).unwrap();
        assert_eq!(library.pose("smile").unwrap()[0], 100.0);
        assert_eq!(library.pose("smile").unwrap()[2], 85.0);
    }
}
