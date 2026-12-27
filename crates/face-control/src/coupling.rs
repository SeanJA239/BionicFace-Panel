//! Mechanically paired servos declared in `face.toml` (`[[couplings]]`).
//!
//! A follower is never commanded on its own: every source claims the master,
//! and the follower's target and per-tick position are derived from the
//! master's. The master is limited to the range its follower can match, and a
//! pair moves no faster than either servo's own rate limit. A coupling is
//! active only while both motors are enabled.

use anyhow::{bail, ensure, Result};
use serde::{Deserialize, Serialize};

use crate::config::MotorChannel;

/// Largest accepted gap, in applied degrees, between a follower value a
/// client sent and the value derived from its master.
///
/// Followers computed by `tools/sampling.py` differ from ours only by float
/// rounding: values cross the wire as JSON and are parsed into f32, whose
/// spacing near 270 degrees is about 3e-5 degrees, and `kdtalker.py` lets a
/// rounded master overshoot its reach by 5e-5 normalized before the follower
/// clamps, at most 0.0075 degrees on the widest 150 degree span. 0.01 degrees
/// covers both and is far below one PCA9685 step (about 0.9 degrees over the
/// 360 degree actuation range), so any accepted mismatch is unobservable.
pub const TOLERANCE_DEG: f32 = 0.01;

/// Rounding slack for checks on values this host computed itself.
const INTERNAL_SLACK_DEG: f32 = 1e-3;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum CouplingMode {
    /// The follower's normalized position is the negated master's, each side
    /// of neutral scaled by that servo's own travel (main's `jawCoupling`).
    MirrorNormalized,
    /// The follower moves the same applied degrees from neutral as the
    /// master, in the opposite direction.
    MirrorDegrees,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub enum CouplingRole {
    Master,
    Follower,
}

/// How one channel takes part in a coupling, for host UIs.
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ChannelCoupling {
    pub role: CouplingRole,
    pub partner: usize,
    pub mode: CouplingMode,
    /// Master logical range the follower can match.
    pub master_min_logical: f32,
    pub master_max_logical: f32,
}

/// An active coupling between two enabled motors.
#[derive(Debug, Clone)]
pub struct Coupling {
    pub master: usize,
    pub follower: usize,
    pub mode: CouplingMode,
    master_min_applied: f32,
    master_max_applied: f32,
}

/// Position on `[-1, 1]` around neutral, each side on its own span.
fn normalized(channel: &MotorChannel, applied: f32) -> f32 {
    let delta = applied - channel.neutral_applied;
    let span = if delta > 0.0 {
        channel.max_applied - channel.neutral_applied
    } else {
        channel.neutral_applied - channel.min_applied
    };
    if span == 0.0 {
        0.0
    } else {
        delta / span
    }
}

fn applied_from_normalized(channel: &MotorChannel, value: f32) -> f32 {
    let applied = if value < 0.0 {
        channel.neutral_applied + value * (channel.neutral_applied - channel.min_applied)
    } else {
        channel.neutral_applied + value * (channel.max_applied - channel.neutral_applied)
    };
    applied.clamp(channel.min_applied, channel.max_applied)
}

/// Normalized range a servo can reach: `-1` needs travel below neutral, `1` above.
fn own_reach(channel: &MotorChannel) -> (f32, f32) {
    (
        if channel.neutral_applied > channel.min_applied {
            -1.0
        } else {
            0.0
        },
        if channel.max_applied > channel.neutral_applied {
            1.0
        } else {
            0.0
        },
    )
}

impl Coupling {
    /// Builds an active coupling and the master range both servos can follow
    /// (`tools/sampling.py` `Sampler.reach`).
    pub fn new(
        channels: &[MotorChannel],
        master: usize,
        follower: usize,
        mode: CouplingMode,
    ) -> Self {
        let (m, f) = (&channels[master], &channels[follower]);
        let (mut low, mut high) = own_reach(m);
        let (follower_low, follower_high) = match mode {
            CouplingMode::MirrorDegrees => {
                let up = f.neutral_applied - f.min_applied;
                let down = f.max_applied - f.neutral_applied;
                (
                    normalized(m, m.neutral_applied - down),
                    normalized(m, m.neutral_applied + up),
                )
            }
            CouplingMode::MirrorNormalized => {
                let (low, high) = own_reach(f);
                (-high, -low)
            }
        };
        low = low.max(follower_low);
        high = high.min(follower_high);
        Self {
            master,
            follower,
            mode,
            master_min_applied: applied_from_normalized(m, low),
            master_max_applied: applied_from_normalized(m, high),
        }
    }

    /// Master applied range the follower can match.
    pub fn master_range(&self) -> (f32, f32) {
        (self.master_min_applied, self.master_max_applied)
    }

    pub fn clamp_master(&self, applied: f32) -> f32 {
        applied.clamp(self.master_min_applied, self.master_max_applied)
    }

    /// The follower's applied angle for a master applied angle.
    pub fn follower_applied(&self, channels: &[MotorChannel], master_applied: f32) -> f32 {
        let (m, f) = (&channels[self.master], &channels[self.follower]);
        let master_applied = self.clamp_master(master_applied);
        match self.mode {
            CouplingMode::MirrorDegrees => (f.neutral_applied
                - (master_applied - m.neutral_applied))
                .clamp(f.min_applied, f.max_applied),
            CouplingMode::MirrorNormalized => {
                applied_from_normalized(f, (-normalized(m, master_applied)).clamp(-1.0, 1.0))
            }
        }
    }

    /// The largest master move towards `target` this tick that keeps both
    /// servos within `max_step` degrees.
    pub fn master_step(
        &self,
        channels: &[MotorChannel],
        current: f32,
        target: f32,
        max_step: f32,
    ) -> f32 {
        let distance = target - current;
        if distance == 0.0 {
            return current;
        }
        let follower_now = self.follower_applied(channels, current);
        let follower_move = |step: f32| {
            (self.follower_applied(channels, current + step.copysign(distance)) - follower_now)
                .abs()
        };
        let mut step = distance.abs().min(max_step);
        if follower_move(step) <= max_step {
            return if step == distance.abs() {
                target
            } else {
                current + step.copysign(distance)
            };
        }
        // The follower is piecewise linear in the master, so bisect for the
        // largest step whose follower move stays within the limit.
        let (mut ok, mut too_far) = (0.0_f32, step);
        for _ in 0..40 {
            step = (ok + too_far) / 2.0;
            if follower_move(step) <= max_step {
                ok = step;
            } else {
                too_far = step;
            }
        }
        current + ok.copysign(distance)
    }

    /// Checks a client-supplied pair, both in applied degrees.
    pub fn check_pair(&self, channels: &[MotorChannel], master: f32, follower: f32) -> Result<()> {
        self.check_master(channels, master, TOLERANCE_DEG)?;
        let expected = self.follower_applied(channels, master);
        ensure!(
            (follower - expected).abs() <= TOLERANCE_DEG,
            "{} is coupled to {}: with {} at {master:.2} deg it must be {expected:.2} deg, \
             not {follower:.2} deg",
            channels[self.follower].name,
            channels[self.master].name,
            channels[self.master].name,
        );
        Ok(())
    }

    fn check_master(&self, channels: &[MotorChannel], master: f32, tolerance: f32) -> Result<()> {
        ensure!(
            master >= self.master_min_applied - tolerance
                && master <= self.master_max_applied + tolerance,
            "{} at {master:.2} deg is outside {:.2}..{:.2} deg, the range its coupled {} can follow",
            channels[self.master].name,
            self.master_min_applied,
            self.master_max_applied,
            channels[self.follower].name,
        );
        Ok(())
    }

    /// Checks two consecutive frames this host computed before they are sent.
    pub fn check_frame(
        &self,
        channels: &[MotorChannel],
        previous: &[f32],
        next: &[f32],
        max_step: f32,
    ) -> Result<()> {
        let (master, follower) = (next[self.master], next[self.follower]);
        self.check_master(channels, master, INTERNAL_SLACK_DEG)?;
        let expected = self.follower_applied(channels, master);
        ensure!(
            (follower - expected).abs() <= INTERNAL_SLACK_DEG,
            "coupled pair {}/{} out of step: {master:.3}/{follower:.3} deg, expected follower {expected:.3}",
            channels[self.master].name,
            channels[self.follower].name,
        );
        for id in [self.master, self.follower] {
            ensure!(
                (next[id] - previous[id]).abs() <= max_step + INTERNAL_SLACK_DEG,
                "{} would move {:.3} deg in one tick, over the {max_step} deg limit",
                channels[id].name,
                (next[id] - previous[id]).abs(),
            );
        }
        Ok(())
    }

    pub fn describe(&self, channels: &[MotorChannel], channel: usize) -> Option<ChannelCoupling> {
        let (role, partner) = if channel == self.master {
            (CouplingRole::Master, self.follower)
        } else if channel == self.follower {
            (CouplingRole::Follower, self.master)
        } else {
            return None;
        };
        let offset = channels[self.master].offset;
        Some(ChannelCoupling {
            role,
            partner,
            mode: self.mode,
            master_min_logical: self.master_min_applied - offset,
            master_max_logical: self.master_max_applied - offset,
        })
    }
}

/// Checks a set of logical targets against every active coupling: a
/// follower may only appear with its master, a master must stay within its
/// coupled range, and a follower that is present must match its master.
pub fn check_targets(
    couplings: &[Coupling],
    channels: &[MotorChannel],
    targets: &[Option<f32>],
) -> Result<()> {
    for coupling in couplings {
        let (m, f) = (&channels[coupling.master], &channels[coupling.follower]);
        match (targets[coupling.master], targets[coupling.follower]) {
            (None, Some(_)) => bail!(
                "{} follows {} and cannot be commanded on its own; send {} instead",
                f.name,
                m.name,
                m.name
            ),
            (Some(master), None) => {
                coupling.check_master(channels, master + m.offset, TOLERANCE_DEG)?
            }
            (Some(master), Some(follower)) => {
                coupling.check_pair(channels, master + m.offset, follower + f.offset)?
            }
            (None, None) => {}
        }
    }
    Ok(())
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use crate::config::tests::channel;

    /// A channel with the given applied limits and neutral, no offset.
    pub(crate) fn servo(id: usize, min: f32, max: f32, neutral: f32) -> MotorChannel {
        MotorChannel {
            min_applied: min,
            max_applied: max,
            neutral_applied: neutral,
            offset: 0.0,
            min_logical: min,
            max_logical: max,
            neutral_logical: neutral,
            ..channel(id)
        }
    }

    #[test]
    fn degrees_mode_narrows_the_master_to_the_follower_travel() {
        // 25/32 from config/face.toml: 32 has only 7 deg above its neutral, so
        // 25 may go at most 7 deg below 205; 32 has 33 deg below neutral, more
        // than 25's 15 deg above, so 25 keeps its own upper limit.
        let mut channels: Vec<MotorChannel> = (0..33).map(channel).collect();
        channels[25] = servo(25, 150.0, 220.0, 205.0);
        channels[32] = servo(32, 160.0, 200.0, 193.0);
        let coupling = Coupling::new(&channels, 25, 32, CouplingMode::MirrorDegrees);
        assert_eq!(coupling.master_range(), (198.0, 220.0));
        assert_eq!(coupling.follower_applied(&channels, 220.0), 178.0);
        assert_eq!(coupling.follower_applied(&channels, 198.0), 200.0);
    }

    #[test]
    fn normalized_mode_keeps_a_neutral_at_the_limit_one_sided() {
        // 26/27: 26's neutral is its upper limit, so it only moves down, and
        // 27 mirrors that upwards on its own 90 deg span.
        let mut channels: Vec<MotorChannel> = (0..33).map(channel).collect();
        channels[26] = servo(26, 120.0, 270.0, 270.0);
        channels[27] = servo(27, 90.0, 240.0, 150.0);
        let coupling = Coupling::new(&channels, 26, 27, CouplingMode::MirrorNormalized);
        assert_eq!(coupling.master_range(), (120.0, 270.0));
        assert_eq!(coupling.follower_applied(&channels, 255.0), 159.0);
        assert_eq!(coupling.follower_applied(&channels, 120.0), 240.0);
    }

    #[test]
    fn a_follower_with_its_neutral_at_a_limit_blocks_one_side_of_the_master() {
        let mut channels: Vec<MotorChannel> = (0..33).map(channel).collect();
        channels[0] = servo(0, 60.0, 120.0, 90.0);
        channels[1] = servo(1, 60.0, 120.0, 60.0);
        // Follower can only go up, so the master can only go down.
        let coupling = Coupling::new(&channels, 0, 1, CouplingMode::MirrorNormalized);
        assert_eq!(coupling.master_range(), (60.0, 90.0));
    }

    #[test]
    fn master_step_slows_the_pair_when_the_follower_is_faster() {
        // Follower span 60 against master span 20: 1 master deg = 3 follower deg.
        let mut channels: Vec<MotorChannel> = (0..33).map(channel).collect();
        channels[0] = servo(0, 80.0, 100.0, 100.0);
        channels[1] = servo(1, 100.0, 160.0, 100.0);
        let coupling = Coupling::new(&channels, 0, 1, CouplingMode::MirrorNormalized);
        let next = coupling.master_step(&channels, 100.0, 80.0, 2.0);
        assert!((next - (100.0 - 2.0 / 3.0)).abs() < 1e-4, "{next}");
        let follower = coupling.follower_applied(&channels, next);
        assert!((follower - 102.0).abs() < 1e-3, "{follower}");
    }
}
