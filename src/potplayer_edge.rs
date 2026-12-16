//! Evidence for PotPlayer sticking at its seekable edge as a single HTTP
//! response passes a 32-bit byte boundary. Timers use monotonic time.
use crate::playback_health::{Mode, Reading};
use std::time::{Duration, Instant};

#[derive(Default)]
pub(crate) struct EdgeWatch {
    last: Option<(Instant, Reading)>,
    moving: u8,
    crossed: Option<Instant>,
    frozen: Option<(Instant, u64, u64)>,
}

impl EdgeWatch {
    pub(crate) fn observe(&mut self, now: Instant, r: Reading) -> bool {
        let Some((then, old)) = self.last.replace((now, r)) else {
            return false;
        };
        let elapsed = now.saturating_duration_since(then);
        let valid = elapsed <= Duration::from_secs(5)
            && old.connection == r.connection
            && r.flowing(old)
            && old.player.generation == r.player.generation;
        let current = r.player.position.zip(r.player.window);
        let previous = old.player.position.zip(old.player.window);
        let Some(((pos, window), (prior, limit))) = current.zip(previous).filter(|_| valid) else {
            self.clear();
            return false;
        };
        if pos.abs_diff(prior) > elapsed.as_millis() as u64 + 5000 || window.abs_diff(limit) > 10000
        {
            self.clear();
            return false;
        }
        // A pause already in progress must never arm recovery. A jump across
        // multiple boundaries is not plausible between adjacent polls.
        if r.bytes >> 32 == (old.bytes >> 32) + 1
            && self.moving >= 2
            && old.player.mode == Mode::Running
        {
            self.crossed = Some(now);
        }
        if self
            .crossed
            .is_some_and(|at| now.saturating_duration_since(at) > Duration::from_secs(60))
        {
            self.clear();
        }
        if r.player.mode == Mode::Running {
            if self.frozen.is_some() {
                self.clear();
            }
            if pos != prior {
                self.moving = self.moving.saturating_add(1);
            }
            return false;
        }
        self.moving = 0;
        if r.player.mode != Mode::Paused
            || pos.abs_diff(window) > 300
            || pos == 0
            || self.crossed.is_none()
        {
            self.clear();
            return false;
        }
        let (since, fixed, edge) = *self.frozen.get_or_insert((now, pos, window));
        if pos != fixed || window != edge {
            self.clear();
            return false;
        }
        now.saturating_duration_since(since) >= Duration::from_secs(8)
    }

    fn clear(&mut self) {
        self.moving = 0;
        self.crossed = None;
        self.frozen = None;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{playback_health::Sample, relay::RelayConnectionState};
    fn sample(s: u64) -> Reading {
        Reading {
            connection: 1,
            state: RelayConnectionState::Streaming,
            reason: None,
            video: 30 * s,
            bytes: (1u64 << 32) - 8_000_000 + s * 1_000_000,
            video_age_ms: Some(120),
            write_age_ms: Some(10),
            writing_ms: None,
            max_write_ms: 0,
            timeouts: 0,
            player: Sample {
                position: Some(if s < 10 { 595_000 + s * 50 } else { 599_900 }),
                window: Some(600_000),
                mode: if s < 10 { Mode::Running } else { Mode::Paused },
                ..Default::default()
            },
        }
    }
    #[test]
    fn requires_a_real_crossing_and_a_stationary_live_edge() {
        for case in 0..10 {
            let mut watch = EdgeWatch::default();
            let start = Instant::now();
            for s in (0..=30).step_by(2) {
                let mut r = sample(s);
                match case {
                    0 => {}
                    1 => r.bytes -= 1_000_000_000,
                    2 if s >= 6 => r.player.mode = Mode::Paused,
                    3 if s >= 10 => r.player.position = Some(598_000),
                    4 if s == 14 => r.player.position = Some(599_800),
                    5 if s >= 14 => r.connection = 2,
                    6 if s == 14 => r.player.window = None,
                    7 if s == 14 => r.player.window = Some(600_005),
                    8 if s == 14 => r.video_age_ms = None,
                    9 => r.bytes += 1u64 << 32,
                    _ => {}
                }
                let result = watch.observe(start + Duration::from_secs(s), r);
                assert_eq!(
                    result,
                    (case == 0 || case == 9) && s >= 18,
                    "case={case} s={s}"
                );
            }
        }
    }
}
