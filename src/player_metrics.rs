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
            let status = match pot_snapshot(pid) {
                Some((state, position)) if matches!(state, 1 | 2) => {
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
    mpv_sample(path, pid).map(|(_, text, _)| text)
}

pub(crate) fn mpv_playback_started(path: &Path, pid: u32) -> bool {
    mpv_sample(path, pid).is_some_and(|(_, _, started)| started)
}

pub(crate) fn pot_playback_started(pid: u32) -> bool {
    pot_snapshot(pid)
        .is_some_and(|(state, position)| state == 2 && position.is_some_and(|ms| ms > 0))
}

fn mpv_sample(path: &Path, pid: u32) -> Option<(i64, String, bool)> {
    let now = Timestamp::now().as_second();
    (0..2)
        .filter_map(|slot| read_slot(path, slot, pid, now))
        .max_by_key(|item| item.0)
}

fn read_slot(path: &Path, slot: u8, pid: u32, now: i64) -> Option<(i64, String, bool)> {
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

fn parse(line: &str, pid: u32, now: i64) -> Option<(i64, String, bool)> {
    let mut parts = line.split(' ');
    let version = parts.next()?;
    if !matches!(version, "v1" | "v2") {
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
    let cache = number(parts.next()?, false);
    let started = if version == "v2" {
        match parts.next()? {
            "playing" => true,
            "waiting" => false,
            _ => return None,
        }
    } else {
        false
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
fn pot_snapshot(pid: u32) -> Option<(usize, Option<usize>)> {
    use windows_sys::Win32::Foundation::{HWND, LPARAM};
    use windows_sys::Win32::UI::WindowsAndMessaging::{
        EnumWindows, GetClassNameW, GetWindowThreadProcessId, SMTO_ABORTIFHUNG,
        SendMessageTimeoutW, WM_USER,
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
    let read = |command| -> Option<usize> {
        let mut result = 0;
        if search.window.is_null() {
            return None;
        }
        let ok = unsafe {
            SendMessageTimeoutW(
                search.window,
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
    Some((state, position))
}

#[cfg(not(windows))]
fn pot_snapshot(_: u32) -> Option<(usize, Option<usize>)> {
    None
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn player_metrics_require_current_session_and_fresh_complete_sample() {
        let sample = "v1 100 9 +2.63 0 31 1.8";
        let (_, label, started) = parse(sample, 9, 101).unwrap();
        assert!(!started);
        assert!(
            label.contains("+2.63 ms")
                && label.contains("解码 0 / 输出 31")
                && label.contains("1.80 s")
        );
        assert!(parse(sample, 8, 101).is_none() && parse(sample, 9, 105).is_none());
        assert!(parse(sample, 9, 99).is_none() && parse("v1 100 9 1 2", 9, 100).is_none());
        let (_, unknown, _) = parse("v1 100 9 NaN - 0 -", 9, 100).unwrap();
        assert!(unknown.contains("A-V —") && unknown.contains("解码 — / 输出 0"));
        assert!(parse("v2 100 9 +2.63 0 31 1.8 playing", 9, 100).unwrap().2);
        assert!(!parse("v2 100 9 - - - - waiting", 9, 100).unwrap().2);
        assert!(parse("v2 100 9 - - - -", 9, 100).is_none());
    }
}
