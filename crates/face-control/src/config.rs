//! Loads and validates the shared `config/face.toml` calibration.

use std::collections::HashSet;
use std::path::Path;

use anyhow::{bail, ensure, Context, Result};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use crate::coupling::{Coupling, CouplingMode};

pub const MOTOR_COUNT: usize = 33;

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct MotorChannel {
    pub id: usize,
    pub name: String,
    /// `None` for a retired motor: its id stays in every array, nothing is wired to it.
    pub board: Option<usize>,
    pub channel: Option<usize>,
    pub board_address: Option<u16>,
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
    /// Couplings whose motors are both enabled; declared ones with a disabled
    /// motor are validated but leave both motors independent.
    pub couplings: Vec<Coupling>,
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
    #[serde(default)]
    couplings: Vec<RawCoupling>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RawCoupling {
    follower: String,
    master: String,
    mode: CouplingMode,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RawMotor {
    id: usize,
    name: String,
    /// Omit both `board` and `channel` to retire a motor.
    board: Option<usize>,
    channel: Option<usize>,
    limits: [f32; 2],
    #[serde(default)]
    offset: f32,
    /// Applied angle at rest; defaults to the middle of `limits`.
    neutral: Option<f32>,
    /// Defaults to true, or false for a retired motor.
    enabled: Option<bool>,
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
    let (channels, couplings) =
        parse(&text).with_context(|| format!("invalid config {}", path.display()))?;
    Ok(FaceConfig {
        channels,
        couplings,
        sha256,
        text,
    })
}

fn parse(text: &str) -> Result<(Vec<MotorChannel>, Vec<Coupling>)> {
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
        let board_address = match (motor.board, motor.channel) {
            (Some(board), Some(channel)) => {
                let Some(&address) = config.board_addresses.get(board) else {
                    bail!("motor {id} uses unconfigured board {board}");
                };
                ensure!(
                    outputs.insert((board, channel)),
                    "motor {id} shares board {board} channel {channel} with another motor"
                );
                Some(address)
            }
            (None, None) => {
                ensure!(
                    motor.enabled != Some(true),
                    "motor {id} is retired (no board/channel) and cannot be enabled"
                );
                None
            }
            _ => bail!("motor {id} must set both board and channel, or neither to retire it"),
        };

        let neutral_applied = motor.neutral.unwrap_or((min_applied + max_applied) / 2.0);
        ensure!(
            (min_applied..=max_applied).contains(&neutral_applied),
            "motor {id} neutral {neutral_applied} outside limits {:?}",
            motor.limits
        );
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
            enabled: motor.enabled.unwrap_or(board_address.is_some()),
        });
    }

    // MOTOR_COUNT unique in-range ids fill every slot, so this cannot fail.
    let channels: Vec<MotorChannel> = slots.into_iter().map(Option::unwrap).collect();
    let couplings = parse_couplings(&channels, config.couplings)?;
    Ok((channels, couplings))
}

fn parse_couplings(channels: &[MotorChannel], raw: Vec<RawCoupling>) -> Result<Vec<Coupling>> {
    let id_of = |name: &str| {
        channels
            .iter()
            .position(|channel| channel.name == name)
            .with_context(|| format!("coupling names unknown motor {name:?}"))
    };
    let mut coupled = HashSet::new();
    let mut couplings = Vec::new();
    for coupling in raw {
        let (master, follower) = (id_of(&coupling.master)?, id_of(&coupling.follower)?);
        ensure!(
            master != follower,
            "motor {:?} cannot follow itself",
            coupling.master
        );
        for id in [master, follower] {
            ensure!(
                coupled.insert(id),
                "motor {:?} appears in more than one coupling",
                channels[id].name
            );
        }
        if channels[master].enabled && channels[follower].enabled {
            couplings.push(Coupling::new(channels, master, follower, coupling.mode));
        }
    }
    Ok(couplings)
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    pub(crate) fn channel(id: usize) -> MotorChannel {
        MotorChannel {
            id,
            name: format!("motor_{id:02}"),
            board: Some(id / 16),
            channel: Some(id % 16),
            board_address: Some(0x40),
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
            "udp_port = 6000\nboard_addresses = [0x40, 0x41, 0x42]\n\
             actuation_range = 360\nwatchdog_timeout_s = 0.5\n",
        );
        for id in 0..MOTOR_COUNT {
            text += &format!("[[motors]]\nname = \"m{id}\"\n{}\n", edit(id));
        }
        text
    }

    fn valid(id: usize) -> String {
        format!(
            "id = {id}\nboard = {}\nchannel = {}\nlimits = [60, 120]",
            id / 16,
            id % 16
        )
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
            8 => format!("{}\noffset = 5\nneutral = 110", valid(id)),
            _ => valid(id),
        });
        let (channels, _) = parse(&text).unwrap();
        let ch = &channels[7];
        assert_eq!((ch.min_logical, ch.max_logical), (50.0, 110.0));
        assert_eq!((ch.neutral_applied, ch.neutral_logical), (90.0, 80.0));
        assert!(!ch.enabled);
        assert_eq!(channels[20].board_address, Some(0x41));

        // An explicit neutral is applied degrees; logical drops the offset.
        let ch = &channels[8];
        assert_eq!((ch.neutral_applied, ch.neutral_logical), (110.0, 105.0));
        assert_eq!(ch.logical_from_normalized(-0.5).unwrap(), 80.0);
        assert_eq!(ch.logical_from_normalized(0.5).unwrap(), 110.0);
    }

    #[test]
    fn retired_motor_frees_its_output_and_stays_disabled() {
        // Motor 5 is retired and motor 21 takes over its old output (board 0, ch 5).
        let (channels, _) = parse(&toml_with(|id| match id {
            5 => "id = 5\nlimits = [60, 120]".into(),
            21 => "id = 21\nboard = 0\nchannel = 5\nlimits = [60, 120]".into(),
            _ => valid(id),
        }))
        .unwrap();
        let retired = &channels[5];
        assert_eq!(
            (retired.board, retired.channel, retired.board_address),
            (None, None, None)
        );
        assert!(!retired.enabled);
        assert!(retired.logical_from_normalized(0.0).is_err());
        assert_eq!(channels[21].board, Some(0));
    }

    #[test]
    fn parse_rejects_inconsistent_configs() {
        let cases: [fn(usize) -> String; 9] = [
            |id| valid(if id == 5 { 4 } else { id }),
            |id| match id {
                5 => valid(5).replace("[60, 120]", "[100, 400]"),
                _ => valid(id),
            },
            |id| match id {
                5 => valid(5).replace("[60, 120]", "[120, 60]"),
                _ => valid(id),
            },
            |id| match id {
                5 => valid(5).replace("board = 0", "board = 3"),
                _ => valid(id),
            },
            |id| match id {
                21 => valid(21).replace("board = 1", "board = 0"),
                _ => valid(id),
            },
            |id| format!("{}\noffest = 3", valid(id)),
            |id| match id {
                5 => format!("{}\nneutral = 121", valid(id)),
                _ => valid(id),
            },
            |id| match id {
                5 => "id = 5\nlimits = [60, 120]\nenabled = true".into(),
                _ => valid(id),
            },
            |id| match id {
                5 => "id = 5\nboard = 0\nlimits = [60, 120]".into(),
                _ => valid(id),
            },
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

    fn coupling(follower: &str, master: &str, mode: &str) -> String {
        format!(
            "[[couplings]]\nfollower = \"{follower}\"\nmaster = \"{master}\"\nmode = \"{mode}\"\n"
        )
    }

    #[test]
    fn couplings_resolve_names_and_skip_disabled_motors() {
        let text = toml_with(|id| match id {
            9 => format!("{}\nenabled = false", valid(id)),
            _ => valid(id),
        }) + &coupling("m2", "m1", "mirror_degrees")
            + &coupling("m9", "m8", "mirror_normalized");
        let (_, couplings) = parse(&text).unwrap();
        assert_eq!(
            couplings.len(),
            1,
            "m9 is disabled, so m8/m9 stay independent"
        );
        assert_eq!((couplings[0].master, couplings[0].follower), (1, 2));
        assert_eq!(couplings[0].mode, CouplingMode::MirrorDegrees);
    }

    #[test]
    fn couplings_reject_unknown_self_repeated_or_chained_motors() {
        for extra in [
            coupling("nope", "m1", "mirror_degrees"),
            coupling("m1", "m1", "mirror_degrees"),
            coupling("m2", "m1", "sideways"),
            coupling("m2", "m1", "mirror_degrees") + &coupling("m3", "m1", "mirror_degrees"),
            coupling("m2", "m1", "mirror_degrees") + &coupling("m3", "m2", "mirror_degrees"),
            coupling("m2", "m1", "mirror_degrees").replace("mode", "ratio = 1\nmode"),
        ] {
            assert!(parse(&(toml_with(valid) + &extra)).is_err(), "{extra}");
        }
    }

    #[test]
    fn repo_config_is_valid() {
        let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../config/face.toml");
        let config = load(&path).unwrap();
        let pairs: Vec<_> = config
            .couplings
            .iter()
            .map(|c| (c.master, c.follower, c.mode))
            .collect();
        assert_eq!(
            pairs,
            [
                (26, 27, CouplingMode::MirrorNormalized),
                (25, 32, CouplingMode::MirrorDegrees)
            ]
        );
    }
}
