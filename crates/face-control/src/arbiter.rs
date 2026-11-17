//! Per-channel arbitration between control sources.
//!
//! Each source claims individual channels with a logical value. A channel is
//! driven by its highest-priority claim; a channel nobody claims holds its last
//! target rather than snapping anywhere.

use crate::config::MOTOR_COUNT;
use crate::protocol::Source;

impl Source {
    /// Highest priority first. Operator input outranks automated sources.
    pub const BY_PRIORITY: [Source; 3] = [Source::Manual, Source::Playback, Source::Algorithm];

    pub fn name(self) -> &'static str {
        match self {
            Source::Manual => "manual",
            Source::Playback => "playback",
            Source::Algorithm => "algorithm",
        }
    }

    fn index(self) -> usize {
        Self::BY_PRIORITY
            .iter()
            .position(|source| *source == self)
            .expect("every source is ranked")
    }
}

pub struct Arbiter {
    claims: [[Option<f32>; MOTOR_COUNT]; Source::BY_PRIORITY.len()],
}

impl Arbiter {
    pub fn new() -> Self {
        Self {
            claims: [[None; MOTOR_COUNT]; Source::BY_PRIORITY.len()],
        }
    }

    pub fn claim(&mut self, source: Source, motor_id: usize, logical: f32) {
        self.claims[source.index()][motor_id] = Some(logical);
    }

    pub fn release(&mut self, source: Source, motor_id: usize) {
        self.claims[source.index()][motor_id] = None;
    }

    pub fn release_all(&mut self, source: Source) {
        self.claims[source.index()] = [None; MOTOR_COUNT];
    }

    /// Atomically replaces every claim held by `source`.
    pub fn replace_all(&mut self, source: Source, claims: [Option<f32>; MOTOR_COUNT]) {
        self.claims[source.index()] = claims;
    }

    pub fn is_claimed(&self, source: Source, motor_id: usize) -> bool {
        self.claims[source.index()][motor_id].is_some()
    }

    /// The winning `(source, logical value)` for `motor_id`, if anyone claims it.
    pub fn winner(&self, motor_id: usize) -> Option<(Source, f32)> {
        Source::BY_PRIORITY
            .iter()
            .find_map(|&source| self.claims[source.index()][motor_id].map(|value| (source, value)))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn highest_priority_claim_wins_and_release_falls_back() {
        let mut arbiter = Arbiter::new();
        assert_eq!(arbiter.winner(0), None);

        arbiter.claim(Source::Playback, 0, 100.0);
        assert_eq!(arbiter.winner(0), Some((Source::Playback, 100.0)));

        arbiter.claim(Source::Algorithm, 0, 110.0);
        assert_eq!(arbiter.winner(0), Some((Source::Playback, 100.0)));

        arbiter.claim(Source::Manual, 0, 80.0);
        assert_eq!(arbiter.winner(0), Some((Source::Manual, 80.0)));
        assert_eq!(arbiter.winner(1), None);

        arbiter.release(Source::Manual, 0);
        assert_eq!(arbiter.winner(0), Some((Source::Playback, 100.0)));

        arbiter.release_all(Source::Playback);
        assert_eq!(arbiter.winner(0), Some((Source::Algorithm, 110.0)));

        let mut replacement = [None; MOTOR_COUNT];
        replacement[1] = Some(70.0);
        arbiter.replace_all(Source::Algorithm, replacement);
        assert_eq!(arbiter.winner(0), None);
        assert_eq!(arbiter.winner(1), Some((Source::Algorithm, 70.0)));
    }
}
