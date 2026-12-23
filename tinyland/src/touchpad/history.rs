use std::time::Duration;

use super::Timestamp;
use super::Vec2;

const SAMPLES: usize = 16;
const WINDOW: Duration = Duration::from_millis(60);
const SHORTEST_SPAN: f64 = 0.001;

/// Recent travel, from which velocity is measured over a short window.
#[derive(Clone, Copy, Debug)]
pub(super) struct History {
    samples: [(Timestamp, Vec2); SAMPLES],
    next: usize,
    len: usize,
    travel: Vec2,
}

impl History {
    pub(super) fn starting(now: Timestamp) -> Self {
        let mut samples = [(Timestamp::default(), Vec2::ZERO); SAMPLES];
        samples[0].0 = now;
        Self { samples, next: 1, len: 1, travel: Vec2::ZERO }
    }

    pub(super) fn push(&mut self, now: Timestamp, delta: Vec2) {
        self.travel += delta;
        self.samples[self.next] = (now, self.travel);
        self.next = (self.next + 1) % SAMPLES;
        self.len = (self.len + 1).min(SAMPLES);
    }

    /// Velocity per second up to `now`. Time since the last sample counts as stillness.
    pub(super) fn velocity(&self, now: Timestamp) -> Vec2 {
        let mut oldest: Option<(Timestamp, Vec2)> = None;
        for &(time, travel) in &self.samples[..self.len] {
            let recent = time < now && now.since(time) <= WINDOW;
            if recent && oldest.is_none_or(|(best, _)| time < best) { oldest = Some((time, travel)); }
        }
        let Some((time, travel)) = oldest else { return Vec2::ZERO };
        (self.travel - travel) * (1.0 / now.since(time).as_secs_f64().max(SHORTEST_SPAN))
    }
}
