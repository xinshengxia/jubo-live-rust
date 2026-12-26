use crate::playback_health::{Mode, Sample};
use jiff::{Timestamp, tz::TimeZone};
use std::{
    fs::File,
    io::Read,
    path::{Path, PathBuf},
    time::{Duration, Instant},
};

#[derive(Default)]
pub(crate) struct PlayerMetrics {
    pub(crate) state_file: Option<PathBuf>,
    last_read: Option<(Instant, u32, String)>,
}

impl PlayerMetrics {
    pub(crate) fn summary(&mut self, pid: u32, force: bool, player: crate::core::Player) -> String {
        if !force
            && let Some((at, cached_pid, text)) = &self.last_read
            && *cached_pid == pid
            && at.elapsed() < Duration::from_millis(500)
        {
            return text.clone();
        }
        let text = if player == crate::core::Player::PotPlayer {
            let status = match pot_snapshot(pid, false) {
                Some((state, position, _)) if matches!(state, 1 | 2) => {
                    let label = if state == 2 { "播放中" } else { "暂停" };
                    match position {
                        Some(ms) => format!("{label} · 播放位置 {:.1} s", ms as f64 / 1000.0),
                        None => label.into(),
                    }
                }
                Some(_) => "停止或无媒体".into(),
                None => "状态不可用".into(),
            };
            format!(
                "PotPlayer {status}  ·  A-V —  ·  丢帧 解码 — / 输出 —  ·  缓存 —（PotPlayer 未提供）"
            )
        } else {
            self.state_file
                .as_deref()
                .and_then(|path| latest_mpv_sample(path, pid))
                .unwrap_or_else(|| "mpv 暂无新采样".into())
        };
        self.last_read = Some((Instant::now(), pid, text.clone()));
        text
    }
}

pub(crate) fn latest_mpv_sample(path: &Path, pid: u32) -> Option<String> {
    let (_, mut text, _, activity) = mpv_sample(path, pid)?;
    if activity.is_some_and(|sample| sample.mode == Mode::Detached) {
        return Some("mpv 已切换媒体".into());
    }
    if let Some(sample) = activity
        && sample.mode == Mode::Running
        && let Some(gap) = local_gap(path, pid, sample.generation)
    {
        text.push_str(&format!("  ·  本机积压约 {:.1} 秒", gap as f64 / 1000.0));
    }
    Some(text)
}

fn local_gap(path: &Path, pid: u32, generation: u64) -> Option<u32> {
    let mut name = path.as_os_str().to_os_string();
    name.push(".lag");
    let mut line = String::new();
    File::open(name)
        .ok()?
        .take(128)
        .read_to_string(&mut line)
        .ok()?;
    let mut words = line.strip_suffix('\n')?.split_whitespace();
    let now = Timestamp::now().as_second();
    if words.next()? != "v1"
        || !(now - 3..=now).contains(&words.next()?.parse().ok()?)
        || words.next()?.parse::<u32>().ok()? != pid
        || words.next()?.parse::<u64>().ok()? != generation
    {
        return None;
    }
    let ms = words.next()?.parse::<u32>().ok()?;
    (ms <= 120_000 && words.next().is_none()).then_some(ms)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum MpvPhase {
    Waiting,
    Playing,
    Detached,
}

pub(crate) fn mpv_phase(path: &Path, pid: u32) -> MpvPhase {
    match mpv_sample(path, pid) {
        Some((_, _, _, Some(s))) if s.mode == Mode::Detached => MpvPhase::Detached,
        Some((_, _, true, _)) => MpvPhase::Playing,
        _ => MpvPhase::Waiting,
    }
}

pub(crate) fn mpv_detached(path: &Path, pid: u32) -> bool {
    mpv_phase(path, pid) == MpvPhase::Detached
}

pub(crate) fn pot_playback_started(pid: u32) -> bool {
    pot_snapshot(pid, false)
        .is_some_and(|(state, position, _)| state == 2 && position.is_some_and(|ms| ms > 0))
}

type Metrics = (i64, String, bool, Option<Sample>);
type PotSnapshot = (usize, Option<usize>, Option<usize>);

/// Separate from the first-frame latch. Unreadable or legacy slots are unknown.
pub(crate) fn activity(
    player: crate::core::Player,
    path: Option<&Path>,
    pid: u32,
) -> Option<Sample> {
    match player {
        crate::core::Player::Mpv => mpv_sample(path?, pid)?.3,
        crate::core::Player::PotPlayer => {
            let (state, position, window) = pot_snapshot(pid, true)?;
            Some(Sample {
                position: Some(position? as u64),
                window: window.map(|ms| ms as u64),
                mode: match state {
                    1 => Mode::Paused,
                    2 => Mode::Running,
                    _ => return None,
                },
                ..Default::default()
            })
        }
    }
}

fn mpv_sample(path: &Path, pid: u32) -> Option<Metrics> {
    let now = Timestamp::now().as_second();
    (0..2)
        .filter_map(|slot| read_slot(path, slot, pid, now))
        .max_by_key(|item| item.0)
}

fn read_slot(path: &Path, slot: u8, pid: u32, now: i64) -> Option<Metrics> {
    let mut name = path.as_os_str().to_owned();
    name.push(format!(".metrics{slot}"));
    let mut text = String::new();
    File::open(name)
        .ok()?
        .take(256)
        .read_to_string(&mut text)
        .ok()?;
    if text.len() >= 256 {
        return None;
    }
    parse(text.strip_suffix('\n')?.trim_end_matches('\r'), pid, now)
}

fn parse(line: &str, pid: u32, now: i64) -> Option<Metrics> {
    let mut parts = line.split(' ');
    let version = parts.next()?;
    if !matches!(version, "v1" | "v2" | "v3") {
        return None;
    }
    let stamp = parts.next()?.parse::<i64>().ok()?;
    if parts.next()?.parse::<u32>().ok()? != pid || !(now.saturating_sub(4)..=now).contains(&stamp)
    {
        return None;
    }
    let av = number(parts.next()?, true);
    let decoder = count(parts.next()?);
    let output = count(parts.next()?);
    let cache_field = parts.next()?;
    let cache = number(cache_field, false);
    let started = if version != "v1" {
        match parts.next()? {
            "playing" => true,
            "waiting" => false,
            _ => return None,
        }
    } else {
        false
    };
    let activity = if version == "v3" {
        let position = match parts.next()? {
            "-" => None,
            value => Some(value.parse().ok()?),
        };
        let mode = match parts.next()? {
            "paused" => Mode::Paused,
            "detached" => Mode::Detached,
            "seeking" => Mode::Seeking,
            "idle" => Mode::Idle,
            "retrying" => Mode::Retrying,
            "buffering" => Mode::Buffering,
            "running" => Mode::Running,
            _ => return None,
        };
        let cache_ms = match cache_field {
            "-" => None,
            value => {
                let seconds: f64 = value.parse().ok()?;
                if !(0.0..=1e10).contains(&seconds) {
                    return None;
                }
                Some((seconds * 1000.0) as u64)
            }
        };
        Some(Sample {
            position,
            mode,
            cache_ms,
            generation: parts.next()?.parse().ok()?,
            stamp: Some(stamp),
            window: None,
        })
    } else {
        None
    };
    if parts.next().is_some() {
        return None;
    }
    let time = Timestamp::from_second(stamp)
        .ok()?
        .to_zoned_datetime(TimeZone::system());
    Some((
        stamp,
        format!(
            "A-V {av} ms  ·  丢帧 解码 {decoder} / 输出 {output}  ·  缓存 {cache} s  ·  采样 {}",
            time.strftime("%H:%M:%S")
        ),
        started,
        activity,
    ))
}

fn number(field: &str, signed: bool) -> String {
    match field.parse::<f64>() {
        Ok(n) if n.is_finite() && n.abs() <= 1e10 && (signed || n >= 0.0) => {
            if signed && n != 0.0 {
                format!("{n:+.2}")
            } else {
                format!("{n:.2}")
            }
        }
        _ => "—".into(),
    }
}

fn count(field: &str) -> String {
    field
        .parse::<u64>()
        .map(|n| n.to_string())
        .unwrap_or_else(|_| "—".into())
}

#[cfg(windows)]
pub(crate) fn pot_window(pid: u32) -> Option<windows_sys::Win32::Foundation::HWND> {
    use windows_sys::Win32::Foundation::{HWND, LPARAM};
    use windows_sys::Win32::UI::WindowsAndMessaging::{
        EnumWindows, GetClassNameW, GetWindowThreadProcessId,
    };
    struct Search {
        pid: u32,
        window: HWND,
    }
    unsafe extern "system" fn visit(window: HWND, context: LPARAM) -> i32 {
        let search = unsafe { &mut *(context as *mut Search) };
        let mut owner = 0;
        unsafe { GetWindowThreadProcessId(window, &mut owner) };
        if owner == search.pid {
            let mut class = [0u16; 64];
            let n = unsafe { GetClassNameW(window, class.as_mut_ptr(), 64) };
            if matches!(
                String::from_utf16_lossy(&class[..n.max(0) as usize]).as_str(),
                "PotPlayer64" | "PotPlayer"
            ) {
                search.window = window;
                return 0;
            }
        }
        1
    }
    let mut search = Search {
        pid,
        window: std::ptr::null_mut(),
    };
    unsafe { EnumWindows(Some(visit), (&mut search as *mut Search) as LPARAM) };
    (!search.window.is_null()).then_some(search.window)
}

#[cfg(windows)]
fn pot_snapshot(pid: u32, read_window: bool) -> Option<PotSnapshot> {
    use windows_sys::Win32::UI::WindowsAndMessaging::{
        GetWindowThreadProcessId, SMTO_ABORTIFHUNG, SendMessageTimeoutW, WM_USER,
    };
    let window = pot_window(pid)?;
    let read = |command| -> Option<usize> {
        let mut result = 0;
        let mut owner = 0;
        if unsafe { GetWindowThreadProcessId(window, &mut owner) } == 0 || owner != pid {
            return None;
        }
        let ok = unsafe {
            SendMessageTimeoutW(
                window,
                WM_USER,
                command,
                0,
                SMTO_ABORTIFHUNG,
                25,
                &mut result,
            )
        };
        (ok != 0).then_some(result)
    };
    let state = read(0x5006)?;
    let position = matches!(state, 1 | 2)
        .then(|| read(0x5004).filter(|p| *p <= i32::MAX as usize))
        .flatten();
    let window = position
        .filter(|_| read_window)
        .and_then(|_| read(0x5002).filter(|p| (1..=i32::MAX as usize).contains(p)));
    Some((state, position, window))
}

#[cfg(not(windows))]
fn pot_snapshot(_: u32, _: bool) -> Option<PotSnapshot> {
    None
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn mpv_detachment_requires_a_complete_fresh_owned_record() {
        let temp = tempfile::tempdir().unwrap();
        let state = temp.path().join("state");
        let slot = temp.path().join("state.metrics0");
        let now = Timestamp::now().as_second();
        let line = format!("v3 {now} 11 - - - - waiting - detached 2");
        std::fs::write(&slot, &line).unwrap();
        assert!(!mpv_detached(&state, 11));
        std::fs::write(&slot, format!("{line}\n")).unwrap();
        assert!(mpv_detached(&state, 11));
        assert!(!mpv_detached(&state, 12));
        assert_eq!(latest_mpv_sample(&state, 11).unwrap(), "mpv 已切换媒体");
        std::fs::write(
            &slot,
            format!("v3 {} 11 - - - - waiting - detached 2\n", now - 10),
        )
        .unwrap();
        assert!(!mpv_detached(&state, 11));
        std::fs::write(&slot, format!("v2 {now} 11 - - - - playing\n")).unwrap();
        assert_eq!(mpv_phase(&state, 11), MpvPhase::Playing);
    }

    #[test]
    fn metrics_v3_reject_partial_stale_and_unowned_activity() {
        let sample = "v3 100 9 0 0 7 1.300 playing 23456 buffering 3";
        let m = parse(sample, 9, 101).unwrap();
        assert!(m.2);
        let s = m.3.unwrap();
        assert_eq!(
            (s.mode, s.position, s.cache_ms, s.generation),
            (Mode::Buffering, Some(23456), Some(1300), 3)
        );
        for bad in [
            sample.replace("1.300", "NaN"),
            sample.replace("buffering", "unknown"),
            sample.replace("23456", "-3"),
            format!("{sample} extra"),
        ] {
            assert!(parse(&bad, 9, 101).is_none());
        }
        assert!(parse(sample, 10, 101).is_none());
        assert!(parse(sample, 9, 105).is_none());
        let temp = tempfile::tempdir().unwrap();
        assert!(read_slot(&temp.path().join("state"), 0, 9, 100).is_none());
        let slot = temp.path().join("state.metrics0");
        std::fs::write(&slot, sample).unwrap();
        assert!(read_slot(&temp.path().join("state"), 0, 9, 100).is_none());
        std::fs::write(slot, format!("{sample}\n")).unwrap();
        assert!(read_slot(&temp.path().join("state"), 0, 9, 100).is_some());
    }

    #[test]
    fn player_metrics_require_current_session_and_fresh_complete_sample() {
        let sample = "v1 100 9 +2.63 0 31 1.8";
        let (_, label, started, _) = parse(sample, 9, 101).unwrap();
        assert!(!started);
        assert!(
            label.contains("+2.63 ms")
                && label.contains("解码 0 / 输出 31")
                && label.contains("1.80 s")
        );
        assert!(parse(sample, 8, 101).is_none() && parse(sample, 9, 105).is_none());
        assert!(parse(sample, 9, 99).is_none() && parse("v1 100 9 1 2", 9, 100).is_none());
        let (_, unknown, _, _) = parse("v1 100 9 NaN - 0 -", 9, 100).unwrap();
        assert!(unknown.contains("A-V —") && unknown.contains("解码 — / 输出 0"));
        assert!(parse("v2 100 9 +2.63 0 31 1.8 playing", 9, 100).unwrap().2);
        assert!(!parse("v2 100 9 - - - - waiting", 9, 100).unwrap().2);
        assert!(parse("v2 100 9 - - - -", 9, 100).is_none());
    }
}
