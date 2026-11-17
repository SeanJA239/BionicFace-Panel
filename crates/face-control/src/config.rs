//! Loads and validates the shared `config/face.toml` calibration.

use std::collections::HashSet;
use std::path::Path;

use anyhow::{bail, ensure, Context, Result};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

pub const MOTOR_COUNT: usize = 32;

#[derive(Debug, Clone, Serialize)]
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
    /// Converts a calibrated logical angle to the physical angle sent to the Pi.
    pub fn logical_to_applied(&self, logical: f32) -> f32 {
        if !self.enabled {
            return self.neutral_applied;
        }
        (self.clamp_logical(logical) + self.offset).clamp(self.min_applied, self.max_applied)
    }

    /// Clamps a logical angle to this motor's calibrated range.
    pub fn clamp_logical(&self, logical: f32) -> f32 {
        if !self.enabled {
            self.neutral_logical
        } else {
            logical.clamp(self.min_logical, self.max_logical)
        }
    }

    /// Maps an algorithm value from `[-1, 1]` around the calibrated neutral.
    pub fn logical_from_normalized(&self, normalized: f32) -> Result<f32> {
        ensure!(self.enabled, "motor {:?} is disabled", self.name);
        ensure!(
            normalized.is_finite(),
            "motor {:?} target must be finite",
            self.name
        );
        ensure!(
            (-1.0..=1.0).contains(&normalized),
            "motor {:?} target {normalized} outside -1..1",
            self.name
        );

        let logical = if normalized < 0.0 {
            self.neutral_logical + normalized * (self.neutral_logical - self.min_logical)
        } else {
            self.neutral_logical + normalized * (self.max_logical - self.neutral_logical)
        };
        Ok(logical)
    }
}

pub struct FaceConfig {
    /// Indexed by motor id.
    pub channels: Vec<MotorChannel>,
    /// SHA-256 of the file bytes; the Pi reports the same hash in its handshake.
    pub sha256: String,
    /// The file as loaded, snapshotted into every log session.
    pub text: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RawConfig {
    #[allow(
        dead_code,
        reason = "read by the Pi executor; accepted here so the shared file parses"
    )]
    udp_port: u16,
    board_addresses: Vec<u16>,
    actuation_range: f32,
    #[allow(
        dead_code,
        reason = "read by the Pi executor; accepted here so the shared file parses"
    )]
    watchdog_timeout_s: f32,
    motors: Vec<RawMotor>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RawMotor {
    id: usize,
    name: String,
    board: usize,
    channel: usize,
    limits: [f32; 2],
    #[serde(default)]
    offset: f32,
    #[serde(default = "enabled_by_default")]
    enabled: bool,
}

fn enabled_by_default() -> bool {
    true
}

pub fn load(path: &Path) -> Result<FaceConfig> {
    let raw =
        std::fs::read(path).with_context(|| format!("failed to read config {}", path.display()))?;
    let sha256 = Sha256::digest(&raw)
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect();
    let text = String::from_utf8(raw)
        .with_context(|| format!("config {} is not UTF-8", path.display()))?;
    let channels = parse(&text).with_context(|| format!("invalid config {}", path.display()))?;
    Ok(FaceConfig {
        channels,
        sha256,
        text,
    })
}

fn parse(text: &str) -> Result<Vec<MotorChannel>> {
    let config: RawConfig = toml::from_str(text)?;
    ensure!(
        config.motors.len() == MOTOR_COUNT,
        "expected {MOTOR_COUNT} motors, found {}",
        config.motors.len()
    );

    let mut slots: Vec<Option<MotorChannel>> = vec![None; MOTOR_COUNT];
    let mut outputs = HashSet::new();
    let mut names = HashSet::new();
    for motor in config.motors {
        let id = motor.id;
        let [min_applied, max_applied] = motor.limits;
        ensure!(id < MOTOR_COUNT, "motor id {id} out of range");
        ensure!(slots[id].is_none(), "duplicate motor id {id}");
        ensure!(!motor.name.trim().is_empty(), "motor {id} name is empty");
        ensure!(
            motor.name == motor.name.trim(),
            "motor {id} name {:?} has surrounding whitespace",
            motor.name
        );
        ensure!(
            names.insert(motor.name.clone()),
            "duplicate motor name {:?}",
            motor.name
        );
        ensure!(
            0.0 <= min_applied
                && min_applied <= max_applied
                && max_applied <= config.actuation_range,
            "motor {id} limits {:?} outside 0..{}",
            motor.limits,
            config.actuation_range
        );
        let Some(&board_address) = config.board_addresses.get(motor.board) else {
            bail!("motor {id} uses unconfigured board {}", motor.board);
        };
        ensure!(
            outputs.insert((motor.board, motor.channel)),
            "motor {id} shares board {} channel {} with another motor",
            motor.board,
            motor.channel
        );

        let neutral_applied = (min_applied + max_applied) / 2.0;
        slots[id] = Some(MotorChannel {
            id,
            name: motor.name,
            board: motor.board,
            channel: motor.channel,
            board_address,
            min_applied,
            max_applied,
            offset: motor.offset,
            min_logical: min_applied - motor.offset,
            max_logical: max_applied - motor.offset,
            neutral_applied,
            neutral_logical: neutral_applied - motor.offset,
            enabled: motor.enabled,
        });
    }

    // 32 unique in-range ids fill every slot, so this cannot fail.
    Ok(slots.into_iter().map(Option::unwrap).collect())
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    pub(crate) fn channel(id: usize) -> MotorChannel {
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

    fn toml_with(edit: impl Fn(usize) -> String) -> String {
        let mut text = String::from(
            "udp_port = 6000\nboard_addresses = [0x40, 0x41]\n\
             actuation_range = 360\nwatchdog_timeout_s = 0.5\n",
        );
        for id in 0..MOTOR_COUNT {
            text += &format!(
                "[[motors]]\nname = \"m{id}\"\nchannel = {}\n{}\n",
                id % 16,
                edit(id)
            );
        }
        text
    }

    fn valid(id: usize) -> String {
        format!("id = {id}\nboard = {}\nlimits = [60, 120]", id / 16)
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
        assert_eq!(ch.clamp_logical(110.0), 85.0);
    }

    #[test]
    fn normalized_targets_map_around_asymmetric_neutral() {
        let ch = MotorChannel {
            min_logical: 10.0,
            neutral_logical: 30.0,
            max_logical: 90.0,
            ..channel(0)
        };
        assert_eq!(ch.logical_from_normalized(-1.0).unwrap(), 10.0);
        assert_eq!(ch.logical_from_normalized(-0.5).unwrap(), 20.0);
        assert_eq!(ch.logical_from_normalized(0.0).unwrap(), 30.0);
        assert_eq!(ch.logical_from_normalized(0.5).unwrap(), 60.0);
        assert_eq!(ch.logical_from_normalized(1.0).unwrap(), 90.0);
    }

    #[test]
    fn normalized_targets_reject_invalid_values_and_disabled_motors() {
        let ch = channel(0);
        for value in [f32::NAN, f32::INFINITY, -1.1, 1.1] {
            assert!(ch.logical_from_normalized(value).is_err());
        }
        let disabled = MotorChannel {
            enabled: false,
            ..ch
        };
        assert!(disabled.logical_from_normalized(0.0).is_err());
    }

    #[test]
    fn parse_derives_logical_range_and_neutral() {
        let text = toml_with(|id| match id {
            7 => format!("{}\noffset = 10\nenabled = false", valid(id)),
            _ => valid(id),
        });
        let channels = parse(&text).unwrap();
        let ch = &channels[7];
        assert_eq!((ch.min_logical, ch.max_logical), (50.0, 110.0));
        assert_eq!((ch.neutral_applied, ch.neutral_logical), (90.0, 80.0));
        assert!(!ch.enabled);
        assert_eq!(channels[20].board_address, 0x41);
    }

    #[test]
    fn parse_rejects_inconsistent_configs() {
        let cases: [fn(usize) -> String; 6] = [
            |id| valid(if id == 5 { 4 } else { id }),
            |id| match id {
                5 => "id = 5\nboard = 0\nlimits = [100, 400]".into(),
                _ => valid(id),
            },
            |id| match id {
                5 => "id = 5\nboard = 0\nlimits = [120, 60]".into(),
                _ => valid(id),
            },
            |id| match id {
                5 => "id = 5\nboard = 2\nlimits = [60, 120]".into(),
                _ => valid(id),
            },
            |id| match id {
                21 => "id = 21\nboard = 0\nlimits = [60, 120]".into(),
                _ => valid(id),
            },
            |id| format!("{}\noffest = 3", valid(id)),
        ];
        for (index, case) in cases.iter().enumerate() {
            assert!(parse(&toml_with(case)).is_err(), "case {index} should fail");
        }
    }

    #[test]
    fn parse_rejects_empty_or_duplicate_names() {
        let valid = toml_with(valid);
        let empty = valid.replacen("name = \"m5\"", "name = \"\"", 1);
        assert!(parse(&empty).is_err());
        let whitespace = valid.replacen("name = \"m5\"", "name = \"   \"", 1);
        assert!(parse(&whitespace).is_err());
        let duplicate = valid.replacen("name = \"m5\"", "name = \"m4\"", 1);
        assert!(parse(&duplicate).is_err());
    }

    #[test]
    fn repo_config_is_valid() {
        let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../config/face.toml");
        load(&path).unwrap();
    }
}
