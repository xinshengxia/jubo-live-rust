//! Per-session evidence only. No process control, file names, or stream addresses.
use crate::core::Player;
use crate::relay::{RelayConnectionState as State, RelayConnectionStatistics, RelayFailure};
use std::{
    collections::VecDeque,
    time::{Duration, Instant},
};

const THRESHOLD: Duration = Duration::from_secs(20);
const STALE: Duration = Duration::from_secs(5);
const COOLDOWN: Duration = Duration::from_secs(60);

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Mode {
    #[default]
    Running,
    Paused,
    Seeking,
    Detached,
    Idle,
    Retrying,
    Buffering,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Sample {
    pub position: Option<u64>,
    pub window: Option<u64>,
    pub cache_ms: Option<u64>,
    pub mode: Mode,
    pub generation: u64,
    pub stamp: Option<i64>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Reading {
    pub connection: u64,
    pub state: State,
    pub reason: Option<RelayFailure>,
    pub video: u64,
    pub bytes: u64,
    pub video_age_ms: Option<u64>,
    pub write_age_ms: Option<u64>,
    pub writing_ms: Option<u64>,
    pub max_write_ms: u64,
    pub timeouts: u64,
    pub player: Sample,
}

impl Reading {
    pub(crate) fn new(c: &RelayConnectionStatistics, player: Sample) -> Self {
        Self {
            connection: c.id,
            state: c.state,
            reason: c.last_error,
            video: c.flow.video_tags,
            bytes: c.forwarded_bytes,
            video_age_ms: c.flow.video_age_ms,
            write_age_ms: c.flow.write_age_ms,
            writing_ms: c.flow.writing_ms,
            max_write_ms: c.flow.max_write_ms,
            timeouts: c.flow.write_timeouts,
            player,
        }
    }

    pub(crate) fn flowing(self, prev: Self) -> bool {
        self.state == State::Streaming
            && self.video > prev.video
            && self.bytes > prev.bytes
            && self.video_age_ms.is_some_and(|v| v < 2000)
            && self.write_age_ms.is_some_and(|v| v < 2000)
            && self.writing_ms.unwrap_or(0) < 1000
    }

    fn gap(self) -> bool {
        // CDN segment rotation alone is common. Require a measured video gap.
        self.writing_ms.is_none() && self.video_age_ms.is_some_and(|v| v >= 4000)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Issue {
    PausedAfterGap,
    PotEdge,
    OutputStalled,
    Disconnected,
}
impl Issue {
    pub fn label(self) -> &'static str {
        match self {
            Self::PotEdge => "PotPlayer 在大流量边界持续停在时移窗口尾部",
            Self::PausedAfterGap => "直播流已恢复，PotPlayer 仍暂停",
            Self::OutputStalled => "仍在送流，播放进度持续未更新",
            Self::Disconnected => "播放器连接已断开，播放进度未恢复",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Alert {
    pub serial: u64,
    pub issue: Issue,
}

#[derive(Default, Clone, Debug)]
pub struct View {
    pub alert: Option<Alert>,
    pub status: &'static str,
    pub flow: Option<Reading>,
    pub recovery_ms: Option<u64>,
    /// Seekable time-shift distance, never interpreted as live latency.
    pub rolling_tail_ms: Option<u64>,
}

#[derive(Default)]
pub(crate) struct Monitor {
    previous: Option<(Instant, Reading)>,
    history: VecDeque<(Instant, Reading)>,
    advanced: bool,
    gap: Option<Instant>,
    suspect: Option<(Issue, Instant)>,
    alert: Option<Alert>,
    dismissed: bool,
    last_prompt: Option<Instant>,
    status: &'static str,
    recovering: Option<Instant>,
    recovery_ms: Option<u64>,
    good: u8,
    window: RollingWindow,
    edge: crate::potplayer_edge::EdgeWatch,
}

/// Learn a rolling window from the observed duration plateau and position
/// changes. A growing recording or a stopped clock cannot establish it.
#[derive(Default)]
struct RollingWindow {
    anchor: Option<(Instant, u64)>,
    changes: u8,
    non_linear: bool,
    tail: Option<u64>,
}

impl RollingWindow {
    fn observe(&mut self, now: Instant, old: Sample, current: Sample, flow: bool) {
        let (Some(length), Some(pos), Some(before)) =
            (current.window, current.position, old.position)
        else {
            *self = Self::default();
            return;
        };
        if !flow || current.mode != Mode::Running || pos > length || length == 0 {
            *self = Self::default();
            return;
        }
        let (start, base) = *self.anchor.get_or_insert((now, length));
        // Allow timestamp jitter at the moving edge, but reset on a resize.
        if base.abs_diff(length) > 2000 {
            *self = Self::default();
            self.anchor = Some((now, length));
            return;
        }
        if pos != before {
            self.changes = self.changes.saturating_add(1);
            self.non_linear |= pos < before || pos.abs_diff(before) < 500;
        }
        if self.non_linear
            && self.changes >= 3
            && now.saturating_duration_since(start) >= Duration::from_secs(8)
        {
            self.tail = Some(length - pos);
        }
    }
}

impl Monitor {
    pub(crate) fn replacement(at: Instant) -> Self {
        Self {
            recovering: Some(at),
            last_prompt: Some(at),
            ..Self::default()
        }
    }

    pub(crate) fn view(&self, now: Instant) -> View {
        let flow = self
            .previous
            .filter(|(t, _)| now.saturating_duration_since(*t) <= STALE)
            .map(|(_, r)| r);
        View {
            alert: self.alert.filter(|_| flow.is_some() && !self.dismissed),
            status: if flow.is_none() {
                "等待有效采样"
            } else {
                self.status
            },
            flow,
            recovery_ms: self.recovery_ms,
            rolling_tail_ms: flow.and(self.window.tail),
        }
    }

    pub(crate) fn dismiss(&mut self) {
        self.dismissed = true;
        self.recovering = None;
        self.gap = None;
        self.status = "已忽略本次提示";
    }

    fn clear_suspicion(&mut self) {
        self.suspect = None;
        self.alert = None;
        self.dismissed = false;
    }

    pub(crate) fn invalidate(&mut self) {
        self.previous = None;
        self.window = RollingWindow::default();
        self.edge = Default::default();
        self.advanced = false;
        self.gap = None;
        self.good = 0;
        self.clear_suspicion();
    }

    pub(crate) fn trace(&self, now: Instant) -> String {
        use std::fmt::Write;
        let mut s = String::new();
        for (at, r) in self.history.iter().rev() {
            let age = now.saturating_duration_since(*at).as_secs();
            if age <= 120 {
                let _ = write!(
                    s,
                    " -{age}s#{}:{:?}/{:?}/v{}/b{}/p{:?}/w{:?}",
                    r.connection,
                    r.state,
                    r.player.mode,
                    r.video,
                    r.bytes,
                    r.player.position,
                    r.writing_ms
                );
            }
        }
        s
    }

    // Returning a log line keeps disk I/O outside the session manager's lock.
    pub(crate) fn observe(
        &mut self,
        player: Player,
        now: Instant,
        sample: Option<Reading>,
    ) -> Option<String> {
        let Some(r) = sample else {
            self.invalidate();
            return None;
        };
        while self
            .history
            .front()
            .is_some_and(|(t, _)| now.saturating_duration_since(*t) > Duration::from_secs(120))
        {
            self.history.pop_front();
        }
        if self.history.len() == 60 {
            self.history.pop_front();
        }
        self.history.push_back((now, r));
        let p = r.player;
        let prev = self.previous;
        if !matches!(
            r.state,
            State::Streaming
                | State::Connecting
                | State::Retrying
                | State::WriteFailed
                | State::PlayerDisconnected
        ) || matches!(p.mode, Mode::Seeking | Mode::Retrying | Mode::Detached)
            || (player == Player::Mpv && p.mode == Mode::Paused)
        {
            self.invalidate();
            self.previous = Some((now, r));
            self.status = match p.mode {
                Mode::Seeking => "正在定位",
                Mode::Detached => "已切离原媒体",
                Mode::Retrying => "播放器正在重试",
                Mode::Paused => "已暂停",
                _ => "等待媒体",
            };
            return None;
        }
        let Some((at, old)) = prev.filter(|(at, old)| {
            now.saturating_duration_since(*at) <= STALE
                && old.connection == r.connection
                && old.player.generation == p.generation
                && r.bytes >= old.bytes
                && r.video >= old.video
                && !matches!((old.player.stamp, p.stamp), (Some(a), Some(b)) if b <= a || b.saturating_sub(a) > 5)
        }) else {
            self.invalidate();
            self.status = "正在核对进度";
            self.previous = Some((now, r));
            return None;
        };
        self.previous = Some((now, r));
        let flow = r.flowing(old);
        let positions = old.player.position.zip(p.position);
        let changed = positions.is_some_and(|(a, b)| a != b);
        let seek = positions.is_some_and(|(a, b)| {
            a.abs_diff(b) > now.saturating_duration_since(at).as_millis() as u64 + 5000
        });
        // PotPlayer's live position may move either way inside a rolling window.
        // A large step or a position change while paused invalidates the episode.
        if seek || (p.mode == Mode::Paused && old.player.mode == Mode::Paused && changed) {
            self.invalidate();
            self.previous = Some((now, r));
            self.status = "位置变化，重新采样";
            return None;
        }
        if player == Player::PotPlayer {
            self.window.observe(now, old.player, p, flow);
        }
        let at_edge = player == Player::PotPlayer && self.edge.observe(now, r);
        let forward = positions.is_some_and(|(a, b)| b > a);
        let progressing = forward || (changed && self.window.tail.is_some());
        if p.mode == Mode::Running && progressing && flow {
            self.advanced = true;
            self.good = self.good.saturating_add(1);
            if self.good == 1 && self.suspect.is_some() {
                self.alert = None;
            }
            self.status = if self.good == 1 && self.recovering.is_some() {
                "正在确认恢复"
            } else {
                if self.window.tail.is_some() {
                    "滚动时移中"
                } else {
                    "播放进度正常"
                }
            };
            if self.good >= 2 {
                let since = self
                    .recovering
                    .take()
                    .or_else(|| self.suspect.map(|(_, t)| t))
                    .or(self.gap);
                let report = since.map(|t| {
                    let ms = now.saturating_duration_since(t).as_millis() as u64;
                    self.recovery_ms = Some(ms);
                    format!(
                        "progress confirmed twice recovery_ms={ms} connection={}",
                        r.connection
                    )
                });
                self.gap = None;
                self.clear_suspicion();
                return report;
            }
            return None;
        }
        self.good = 0;
        if r.gap() && self.advanced && old.player.mode != Mode::Paused && p.mode != Mode::Paused {
            self.gap.get_or_insert(now);
        }
        // Only start an episode close to a measured outage. Once diagnosed,
        // don't silently clear it merely because the original outage ages out.
        let post_gap = self.gap.is_some_and(|t| {
            now.saturating_duration_since(t) < Duration::from_secs(120) || self.suspect.is_some()
        });
        let issue = if !self.advanced {
            None
        } else if at_edge {
            Some(Issue::PotEdge)
        } else if player == Player::PotPlayer
            && p.mode == Mode::Paused
            && old.player.mode == Mode::Paused
            && flow
            && post_gap
            && positions.is_some()
            && !changed
        {
            Some(Issue::PausedAfterGap)
        } else if player == Player::Mpv
            && !changed
            && p.mode != Mode::Paused
            && matches!(r.state, State::WriteFailed | State::PlayerDisconnected)
            && (p.position.is_none() || p.cache_ms == Some(0))
        {
            Some(Issue::Disconnected)
        } else if flow
            && !changed
            && matches!(p.mode, Mode::Running | Mode::Buffering | Mode::Idle)
            && ((player == Player::Mpv
                && (p.cache_ms == Some(0)
                    || p.position.is_none()
                    || p.mode == Mode::Buffering
                    || (p.cache_ms.is_some() && old.player.cache_ms == p.cache_ms)))
                || (player == Player::PotPlayer && post_gap && positions.is_some()))
        {
            Some(Issue::OutputStalled)
        } else {
            None
        };
        let Some(issue) = issue else {
            self.clear_suspicion();
            self.status = if r.writing_ms.unwrap_or(0) >= 1000 {
                "等待播放器读取"
            } else if r.gap() {
                "等待上游视频"
            } else if p.mode == Mode::Paused {
                "已暂停"
            } else if p.mode == Mode::Buffering {
                "缓冲中"
            } else {
                "观察播放进度"
            };
            return None;
        };
        if self.suspect.is_none_or(|(kind, _)| kind != issue) {
            self.clear_suspicion();
            self.suspect = Some((issue, now));
        }
        self.status = "正在确认进度停滞";
        let (_, start) = self.suspect?;
        if now.saturating_duration_since(start) >= THRESHOLD {
            self.status = if self.dismissed {
                "已忽略本次提示"
            } else {
                issue.label()
            };
            if self.alert.is_none()
                && !self.dismissed
                && self
                    .last_prompt
                    .is_none_or(|t| now.saturating_duration_since(t) >= COOLDOWN)
            {
                static SERIAL: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);
                self.recovering.get_or_insert(self.gap.unwrap_or(start));
                self.alert = Some(Alert {
                    serial: SERIAL.fetch_add(1, std::sync::atomic::Ordering::Relaxed),
                    issue,
                });
                self.last_prompt = Some(now);
                return Some(format!(
                    "issue={issue:?} reason={:?} max_write_ms={} timeouts={}{}",
                    r.reason,
                    r.max_write_ms,
                    r.timeouts,
                    self.trace(now)
                ));
            }
        }
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    fn frame(s: u64) -> Reading {
        Reading {
            connection: 1,
            state: State::Streaming,
            reason: None,
            video: s * 30,
            bytes: s * 10000,
            video_age_ms: Some(5),
            write_age_ms: Some(10),
            writing_ms: None,
            max_write_ms: 1,
            timeouts: 0,
            player: Sample {
                position: Some(1000 * s),
                cache_ms: Some(4000),
                ..Default::default()
            },
        }
    }
    fn at(t: Instant, s: u64) -> Instant {
        t + Duration::from_secs(s)
    }
    fn replay(player: Player, through: u64, f: impl Fn(u64, &mut Reading)) -> (Monitor, Instant) {
        let start = Instant::now();
        let mut m = Monitor::default();
        for s in (0..=through).step_by(2) {
            let mut r = frame(s);
            f(s, &mut r);
            m.observe(player, at(start, s), Some(r));
        }
        (m, at(start, through))
    }
    fn pause(s: u64, r: &mut Reading) {
        if s == 6 {
            r.video_age_ms = Some(5500);
            r.state = State::Retrying;
        }
        if s >= 8 {
            r.player.position = Some(8000);
            r.player.mode = Mode::Paused;
        }
    }
    #[test]
    fn pot_requires_gap_flow_and_full_threshold_then_respects_dismissal() {
        let (mut m, t) = replay(Player::PotPlayer, 28, pause);
        assert!(m.view(t).alert.is_none());
        let mut r = frame(30);
        pause(30, &mut r);
        let log = m.observe(Player::PotPlayer, at(t, 2), Some(r)).unwrap();
        assert!(log.contains("PausedAfterGap") && !log.contains("http"));
        assert_eq!(m.view(at(t, 2)).alert.unwrap().issue, Issue::PausedAfterGap);
        assert!(m.view(at(t, 8)).alert.is_none());
        m.dismiss();
        for s in (32..200).step_by(2) {
            let mut r = frame(s);
            pause(s, &mut r);
            m.observe(Player::PotPlayer, at(t, s - 28), Some(r));
            assert!(m.view(at(t, s - 28)).alert.is_none());
        }
        assert_eq!(m.history.len(), 60);
    }

    #[test]
    fn ordinary_segment_rotation_then_pause_does_not_prompt() {
        let (m, t) = replay(Player::PotPlayer, 100, |s, r| {
            pause(s, r);
            r.video_age_ms = Some(15);
        });
        assert!(m.view(t).alert.is_none() && m.last_prompt.is_none());
    }

    #[test]
    fn short_pause_or_slow_write_cannot_become_an_outage() {
        for slow in [true, false] {
            let (m, _) = replay(Player::PotPlayer, 80, |s, r| {
                if slow || s < 22 {
                    pause(s, r);
                }
                if slow && s == 6 {
                    r.writing_ms = Some(5400);
                }
            });
            assert!(m.last_prompt.is_none());
        }
    }

    #[test]
    fn rolling_window_adapts_to_duration_and_resets_on_resize_or_missing_data() {
        for duration in [90_000, 301_000, 900_000, 2_400_000] {
            let (mut m, t) = replay(Player::PotPlayer, 24, |s, r| {
                r.player.window = Some(duration);
                r.player.position = Some(duration - 36000 + s % 4 * 60);
            });
            assert_eq!(m.view(t).rolling_tail_ms, Some(36000));
            let mut resized = frame(26);
            resized.player.window = Some(duration + 8000);
            resized.player.position = Some(duration - 36000);
            m.observe(Player::PotPlayer, at(t, 2), Some(resized));
            assert!(m.view(at(t, 2)).rolling_tail_ms.is_none());
            m.observe(Player::PotPlayer, at(t, 4), None);
            assert!(m.view(at(t, 4)).rolling_tail_ms.is_none());
        }
        let (m, t) = replay(Player::PotPlayer, 120, |s, r| {
            r.player.window = Some(s * 1000 + 5000);
        });
        assert!(m.view(t).rolling_tail_ms.is_none());
    }

    #[test]
    fn active_pause_and_rolling_window_are_not_stalls() {
        for paused in [false, true] {
            let (m, t) = replay(Player::PotPlayer, 180, |s, r| {
                r.player.window = Some(600000);
                r.player.position = Some(566000 + s % 4);
                if paused && s >= 8 {
                    r.player.position = Some(566000);
                    r.player.mode = Mode::Paused;
                }
            });
            assert!(m.view(t).alert.is_none());
            assert!(m.last_prompt.is_none());
        }
    }

    #[test]
    fn no_action_on_seek_wait_retry_stale_data_or_new_generation() {
        for case in 0..12 {
            let (m, t) = replay(Player::Mpv, 36, |s, r| {
                if s >= 6 {
                    r.player.position = Some(4000);
                }
                if s == 20 {
                    match case {
                        0 => r.player.mode = Mode::Paused,
                        1 => r.player.mode = Mode::Seeking,
                        2 => r.player.mode = Mode::Retrying,
                        3 => r.connection += 1,
                        4 => r.player.generation += 1,
                        5 => r.state = State::Waiting,
                        6 => r.state = State::Ended,
                        7 => r.player.position = Some(90000),
                        8 => r.writing_ms = Some(5500),
                        9 => r.state = State::PolicyRejected,
                        10 => r.player.mode = Mode::Detached,
                        _ => r.video_age_ms = None,
                    }
                }
            });
            assert!(
                m.view(t).alert.is_none() && m.last_prompt.is_none(),
                "case {case}"
            );
        }
    }

    #[test]
    fn continuous_clock_after_disconnect_and_recovery_need_two_observations() {
        let (mut m, t) = replay(Player::Mpv, 66, |s, r| {
            if s >= 6 {
                r.state = State::WriteFailed;
                r.bytes = 50000;
                r.video = 150;
            }
            if s > 44 {
                r.player.position = None;
                r.player.mode = Mode::Idle;
                r.player.cache_ms = None;
            }
        });
        assert_eq!(m.view(t).alert.unwrap().issue, Issue::Disconnected);
        assert_eq!(m.last_prompt, Some(t));
        assert!(m.observe(Player::Mpv, at(t, 2), Some(frame(68))).is_none());
        assert!(m.observe(Player::Mpv, at(t, 4), Some(frame(70))).is_none());
        assert!(m.view(at(t, 4)).alert.is_none());
        assert!(m.observe(Player::Mpv, at(t, 6), Some(frame(72))).is_some());
        assert_eq!(m.view(at(t, 6)).recovery_ms, Some(26000));
    }

    #[test]
    fn stale_or_missing_samples_cancel_actions_and_reset_the_clock() {
        let (mut m, t) = replay(Player::PotPlayer, 32, pause);
        assert!(m.view(t).alert.is_some());
        m.observe(Player::PotPlayer, at(t, 2), None);
        assert!(m.view(at(t, 2)).alert.is_none());
        let (mut m, t) = replay(Player::PotPlayer, 32, pause);
        m.observe(Player::PotPlayer, at(t, 7), Some(frame(40)));
        assert!(m.view(at(t, 7)).alert.is_none());
        let (m, t) = replay(Player::Mpv, 60, |s, r| {
            r.player.stamp = Some(1);
            if s > 6 {
                r.player.position = Some(6000);
            }
        });
        assert!(m.view(t).alert.is_none());
    }

    #[test]
    fn output_stall_does_not_reprompt_during_replacement_cooldown() {
        let t = Instant::now();
        let mut m = Monitor::replacement(t);
        for s in (0..=60).step_by(2) {
            let mut r = frame(s);
            if s >= 6 {
                r.player.position = Some(4000);
                r.player.cache_ms = Some(0);
            }
            m.observe(Player::Mpv, at(t, s), Some(r));
            assert_eq!(m.view(at(t, s)).alert.is_some(), s == 60);
        }
        assert_eq!(m.recovery_ms, Some(4000));
    }
}
