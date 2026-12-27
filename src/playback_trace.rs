//! Short in-memory trace. Only explicit incident markers persist it.
//! Sample fields are numeric counters and closed enums, never media URLs.
use crate::playback_health::{Reading, Sample};
use std::{
    collections::VecDeque,
    fmt::Write,
    time::{Duration, Instant},
};

#[derive(Default)]
pub(crate) struct Trail {
    points: VecDeque<(Instant, Option<Sample>, Option<Reading>)>,
    marked: Option<(Instant, String)>,
}

fn summarize(player: Option<Sample>, relay: Option<Reading>) -> String {
    let Some(p) = player else { return "?".into() };
    let number = |v: Option<u64>| v.map_or_else(|| "-".into(), |n| n.to_string());
    let mut text = format!(
        "{:?}/p{}/c{}",
        p.mode,
        number(p.position),
        number(p.cache_ms)
    );
    if let Some(r) = relay {
        let _ = write!(
            &mut text,
            "/{:?}/v{}/b{}/w{}/t{}",
            r.state,
            r.video,
            r.bytes,
            number(r.writing_ms),
            r.timeouts
        );
    }
    text
}

impl Trail {
    pub(crate) fn record(
        &mut self,
        now: Instant,
        sample: Option<Sample>,
        relay: Option<Reading>,
    ) -> Option<String> {
        while self.points.len() >= 32
            || self.points.front().is_some_and(|(at, _, _)| {
                now.saturating_duration_since(*at) > Duration::from_secs(30)
            })
        {
            self.points.pop_front();
        }
        self.points.push_back((now, sample, relay));
        let (at, id) = self.marked.as_ref()?;
        let elapsed = now.checked_duration_since(*at)?;
        if elapsed > Duration::from_secs(15) {
            self.marked = None;
            return None;
        }
        Some(format!(
            "incident={id} after_ms={} {}",
            elapsed.as_millis(),
            summarize(sample, relay)
        ))
    }

    pub(crate) fn enable_followup(&mut self, now: Instant, incident: String) {
        self.marked = Some((now, incident));
    }

    pub(crate) fn before(&self, now: Instant) -> String {
        let mut text = String::from("before_ms=");
        for (at, sample, relay) in &self.points {
            if let Some(delta) = now.checked_duration_since(*at)
                && delta <= Duration::from_secs(30)
            {
                let _ = write!(
                    &mut text,
                    " -{}:{}",
                    delta.as_millis(),
                    summarize(*sample, *relay)
                );
            }
        }
        if text.ends_with('=') {
            text.push_str("none");
        }
        text
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn incident_uses_monotonic_time_and_expires() {
        let mut t = Trail::default();
        let start = Instant::now();
        for s in 0..=50 {
            let sample = Sample {
                position: Some(10 * s),
                ..Default::default()
            };
            assert!(
                t.record(start + Duration::from_secs(s), Some(sample), None)
                    .is_none()
            );
        }
        let before = t.before(start + Duration::from_secs(50));
        assert!(
            t.record(start + Duration::from_secs(50), None, None)
                .is_none()
        );
        t.enable_followup(start + Duration::from_secs(50), "abc123".into());
        assert!(before.contains("-30000:Running/p200/"));
        assert!(!before.contains("/p190/") && !before.contains("/b"));
        let end = start + Duration::from_secs(65);
        assert!(
            t.record(end, None, None)
                .unwrap()
                .contains("incident=abc123 after_ms=15000 ?")
        );
        assert!(
            t.record(end + Duration::from_millis(1), None, None)
                .is_none()
        );
        assert!(t.points.len() <= 32);
    }
}
