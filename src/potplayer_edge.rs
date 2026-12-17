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

/// Opt-in unattended recovery. A byte boundary alone is never permission to
/// change playback. Require playback before starvation, a pause at the live
/// edge, a stationary seekable window and renewed delivery on this connection.
#[derive(Default)]
pub(crate) struct ResumeWatch {
    last: Option<(Instant, Reading)>,
    advanced: u8,
    paused: Option<(Instant, u64, u64)>,
    outage: Option<Instant>,
    flowing: u8,
}

impl ResumeWatch {
    pub(crate) fn observe(&mut self, now: Instant, r: Reading) -> bool {
        use crate::relay::RelayConnectionState::*;
        let valid = matches!(r.state, Streaming | Connecting | Retrying)
            && r.writing_ms.unwrap_or(0) < 1000
            && r.video_age_ms.is_some()
            && r.player.position.is_some()
            && r.player.window.is_some()
            && matches!(r.player.mode, Mode::Running | Mode::Paused);
        if !valid {
            *self = Self::default();
            return false;
        }
        let Some((then, old)) = self.last.replace((now, r)) else {
            return false;
        };
        let elapsed = now.saturating_duration_since(then);
        let pos = r.player.position.unwrap();
        let edge = r.player.window.unwrap();
        if elapsed > Duration::from_secs(3)
            || r.connection != old.connection
            || r.video < old.video
            || r.bytes < old.bytes
            || pos.abs_diff(old.player.position.unwrap()) > elapsed.as_millis() as u64 + 5000
            || edge.abs_diff(old.player.window.unwrap()) > 10000
        {
            *self = Self::default();
            return false;
        }
        let flow = r.flowing(old);
        if self.advanced >= 2
            && r.video_age_ms.is_some_and(|age| age >= 3000)
            && self
                .paused
                .is_none_or(|(t, _, _)| now.saturating_duration_since(t) <= Duration::from_secs(3))
        {
            self.outage.get_or_insert(now);
        }
        if self
            .outage
            .is_some_and(|t| now.saturating_duration_since(t) > Duration::from_secs(90))
        {
            *self = Self::default();
            return false;
        }
        if r.player.mode == Mode::Running {
            if self.paused.is_some() {
                *self = Self::default();
                return false;
            }
            if flow && Some(pos) != old.player.position {
                self.advanced = self.advanced.saturating_add(1);
                self.flowing = self.flowing.saturating_add(1);
                if self.flowing >= 2 {
                    self.outage = None;
                }
            } else {
                self.flowing = 0;
            }
            return false;
        }
        if self.advanced < 2 || pos == 0 || pos.abs_diff(edge) > 350 {
            *self = Self::default();
            return false;
        }
        if self.paused.is_none() {
            self.flowing = 0;
        }
        let (when, fixed, limit) = *self.paused.get_or_insert((now, pos, edge));
        if pos != fixed
            || edge != limit
            || (self.outage.is_none()
                && now.saturating_duration_since(when) > Duration::from_secs(3))
        {
            *self = Self::default();
            return false;
        }
        self.flowing = if flow {
            self.flowing.saturating_add(1)
        } else {
            0
        };
        if self.outage.is_some()
            && self.flowing >= 3
            && now.saturating_duration_since(when) >= Duration::from_secs(8)
        {
            *self = Self::default();
            return true;
        }
        false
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
    fn unattended_recovery_requires_starvation_frozen_edge_and_resumed_input() {
        use crate::relay::RelayConnectionState::*;
        for case in 0..12 {
            let mut watch = ResumeWatch::default();
            let start = Instant::now();
            let mut hits = Vec::new();
            for s in 0..40u64 {
                let mut r = sample(s);
                r.bytes = s * 10000;
                let pause = if case == 1 { 3 } else { 8 };
                if s < pause {
                    r.player.mode = Mode::Running;
                    r.player.position = Some(594000 + s * 650);
                } else {
                    r.player.mode = Mode::Paused;
                    r.player.position = Some(600050);
                }
                if (8..20).contains(&s) && case != 2 {
                    r.state = Connecting;
                    r.video_age_ms = Some((s - 7) * 1000);
                    r.video = 7 * 30;
                    r.bytes = 7 * 10000;
                }
                match case {
                    3 if s >= 8 => r.player.position = Some(594000),
                    4 if s == 15 => r.player.position = Some(600150),
                    5 if s == 12 => r.player.window = None,
                    6 if s == 15 => r.state = Waiting,
                    7 if s >= 18 => r.connection = 2,
                    8 if s == 20 => r.player.mode = Mode::Running,
                    9 if s >= 20 => r.video_age_ms = Some(6000),
                    10 if s == 19 => r.writing_ms = Some(3000),
                    11 if s >= 20 => r.player.window = Some(610000),
                    _ => {}
                }
                if watch.observe(start + Duration::from_secs(s), r) {
                    hits.push(s);
                }
            }
            if case == 0 {
                assert_eq!(hits, vec![22]);
            } else {
                assert!(hits.is_empty(), "case {case}: {hits:?}");
            }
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
