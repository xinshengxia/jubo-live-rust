//! Bind Ctrl+R to the playback window of one PotPlayer launched by this app.
//! The helper exits with that process, even if the launcher is closed first.

#[cfg(windows)]
pub(super) use native::start;
#[cfg(windows)]
pub use native::watch;

#[cfg(not(windows))]
pub fn watch(_: u32, _: u64) -> anyhow::Result<()> {
    anyhow::bail!("PotPlayer 需要 Windows")
}

#[cfg(windows)]
mod native {
    use super::super::CliHistory;
    use anyhow::{Context, Result, ensure};
    use std::io::{Read, Write};
    use std::os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle};
    use std::{
        io,
        process::{Child, Stdio},
        ptr,
    };
    use windows_sys::Win32::{
        Foundation::{FILETIME, HANDLE, HWND, WAIT_FAILED, WAIT_OBJECT_0, WAIT_TIMEOUT},
        System::Threading::{
            GetCurrentThreadId, GetProcessTimes, INFINITE, OpenProcess,
            PROCESS_QUERY_LIMITED_INFORMATION, PROCESS_SYNCHRONIZE, WaitForSingleObject,
        },
        UI::{
            Accessibility::{HWINEVENTHOOK, SetWinEventHook, UnhookWinEvent},
            Input::KeyboardAndMouse::{
                MOD_CONTROL, MOD_NOREPEAT, RegisterHotKey, UnregisterHotKey,
            },
            WindowsAndMessaging::{
                EVENT_SYSTEM_FOREGROUND, GetClassNameW, GetForegroundWindow,
                GetWindowThreadProcessId, MSG, MWMO_INPUTAVAILABLE, MsgWaitForMultipleObjectsEx,
                PM_REMOVE, PeekMessageW, PostMessageW, PostThreadMessageW, QS_ALLINPUT,
                WINEVENT_OUTOFCONTEXT, WM_APP, WM_COMMAND, WM_HOTKEY,
            },
        },
    };

    const VK_R: u32 = b'R' as u32;
    // PotPlayer's native "Reopen Current/Last File" menu command (also bound to Ctrl+Y).
    const REOPEN_FILE: usize = 10385;

    fn started(handle: HANDLE) -> io::Result<u64> {
        let (mut creation, mut exit, mut kernel, mut user) = (
            FILETIME::default(),
            FILETIME::default(),
            FILETIME::default(),
            FILETIME::default(),
        );
        if unsafe { GetProcessTimes(handle, &mut creation, &mut exit, &mut kernel, &mut user) } == 0
        {
            return Err(io::Error::last_os_error());
        }
        Ok((u64::from(creation.dwHighDateTime) << 32) | u64::from(creation.dwLowDateTime))
    }

    const RESUME_RELAY: &str = "LIVE_HUB_POT_RESUME_RELAY";
    const HISTORY_PIPE: &str = "LIVE_HUB_POT_HISTORY_PIPE";
    pub(in crate::playback) fn start(
        player: &Child,
        relay: Option<&str>,
        trace: &crate::startup::Trace,
        history: Option<&CliHistory>,
    ) -> Result<()> {
        let mut command = super::super::command(&std::env::current_exe()?);
        trace.attach(&mut command);
        command.env_remove(RESUME_RELAY);
        if let Some(url) = relay {
            command.env(RESUME_RELAY, url);
        }
        let pending = history.map(serde_json::to_vec).transpose()?;
        command.env_remove(HISTORY_PIPE);
        if let Some(request) = &pending {
            ensure!(request.len() <= 65536, "PotPlayer 观看记录请求过长");
            command.env(HISTORY_PIPE, "1").stdin(Stdio::piped());
        } else {
            command.stdin(Stdio::null());
        }
        let mut child = command
            .arg("potplayer-reload")
            .arg(player.id().to_string())
            .arg(started(player.as_raw_handle())?.to_string())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()?;
        if let Some(bytes) = pending {
            child
                .stdin
                .take()
                .context("缺少观看记录管道")?
                .write_all(&bytes)?;
        }
        Ok(())
    }

    fn read_history() -> Option<CliHistory> {
        if std::env::var(HISTORY_PIPE).as_deref() != Ok("1") {
            return None;
        }
        let mut bytes = Vec::new();
        io::stdin().take(65537).read_to_end(&mut bytes).ok()?;
        if bytes.len() > 65536 {
            return None;
        }
        serde_json::from_slice(&bytes).ok()
    }

    fn foreground_player(pid: u32) -> HWND {
        let hwnd = unsafe { GetForegroundWindow() };
        let mut owner = 0;
        if hwnd.is_null()
            || unsafe { GetWindowThreadProcessId(hwnd, &mut owner) } == 0
            || owner != pid
        {
            return ptr::null_mut();
        }
        let mut class = [0u16; 64];
        let len = unsafe { GetClassNameW(hwnd, class.as_mut_ptr(), class.len() as i32) };
        let name = String::from_utf16_lossy(&class[..len.max(0) as usize]);
        if name == "PotPlayer64" || name == "PotPlayer" {
            hwnd
        } else {
            ptr::null_mut()
        }
    }

    unsafe extern "system" fn focus_changed(
        _: HWINEVENTHOOK,
        _: u32,
        _: HWND,
        _: i32,
        _: i32,
        _: u32,
        _: u32,
    ) {
        // Out-of-context callbacks run on this helper's message-pumping thread.
        unsafe { PostThreadMessageW(GetCurrentThreadId(), WM_APP, 0, 0) };
    }

    fn input_stamp() -> Option<u32> {
        use windows_sys::Win32::UI::Input::KeyboardAndMouse::{GetLastInputInfo, LASTINPUTINFO};
        let mut info = LASTINPUTINFO {
            cbSize: std::mem::size_of::<LASTINPUTINFO>() as u32,
            dwTime: 0,
        };
        (unsafe { GetLastInputInfo(&mut info) } != 0).then_some(info.dwTime)
    }

    // An explicitly requested unattended session only. Never synthesize input
    // or change focus. A new input event or an ambiguous relay cancels the arm.
    fn resume_worker(process: std::sync::Arc<OwnedHandle>, pid: u32, url: String) {
        use crate::playback_health::Reading;
        use crate::potplayer_edge::ResumeWatch;
        use std::time::{Duration, Instant};
        let handle = process.as_raw_handle();
        let mut watch = ResumeWatch::default();
        let mut input = input_stamp();
        let mut acted = None;
        let mut last_action: Option<Instant> = None;
        while unsafe { WaitForSingleObject(handle, 1000) } == WAIT_TIMEOUT {
            let began = Instant::now();
            let maybe = (|| {
                let stats = crate::relay::query_statistics(&url).ok()?;
                if stats.active_streams != 1 {
                    return None;
                }
                let c = stats.connections.iter().find(|c| {
                    matches!(
                        c.state,
                        crate::relay::RelayConnectionState::Streaming
                            | crate::relay::RelayConnectionState::Retrying
                            | crate::relay::RelayConnectionState::Connecting
                    )
                })?;
                let sample =
                    crate::player_metrics::activity(crate::core::Player::PotPlayer, None, pid)?;
                Some(Reading::new(c, sample))
            })();
            let last = input_stamp();
            let idle = last.is_some() && last == input;
            input = last;
            let Some(r) = maybe.filter(|r| {
                idle && began.elapsed() < Duration::from_secs(1)
                    && last_action.is_none_or(|t| t.elapsed() >= Duration::from_secs(60))
                    && acted != Some(r.connection)
            }) else {
                watch = ResumeWatch::default();
                continue;
            };
            if !watch.observe(Instant::now(), r) {
                continue;
            }
            acted = Some(r.connection);
            let Some(hwnd) = crate::player_metrics::pot_window(pid) else {
                continue;
            };
            let mut owner = 0;
            if crate::player_metrics::activity(crate::core::Player::PotPlayer, None, pid)
                != Some(r.player)
                || input_stamp() != input
                || unsafe { GetWindowThreadProcessId(hwnd, &mut owner) } == 0
                || owner != pid
                || unsafe { WaitForSingleObject(handle, 0) } != WAIT_TIMEOUT
            {
                continue;
            }
            if unsafe { PostMessageW(hwnd, WM_COMMAND, REOPEN_FILE, 0) } != 0 {
                last_action = Some(Instant::now());
            }
        }
    }

    pub fn watch(pid: u32, expected_start: u64) -> Result<()> {
        let handle = unsafe {
            OpenProcess(
                PROCESS_SYNCHRONIZE | PROCESS_QUERY_LIMITED_INFORMATION,
                0,
                pid,
            )
        };
        if handle.is_null() {
            return Err(io::Error::last_os_error()).context("PotPlayer 已退出或无法访问");
        }
        let process = unsafe { OwnedHandle::from_raw_handle(handle) };
        ensure!(
            started(process.as_raw_handle())? == expected_start,
            "PotPlayer 会话已更换"
        );

        let process = std::sync::Arc::new(process);
        if let Some(history) = read_history() {
            let watched = process.clone();
            let _ = std::thread::Builder::new()
                .name("pot-history".into())
                .spawn(move || {
                    let began = std::time::Instant::now();
                    let mut gate = crate::player_metrics::PotProgressGate::default();
                    while unsafe { WaitForSingleObject(watched.as_raw_handle(), 0) } == WAIT_TIMEOUT
                    {
                        if gate.poll(pid, began)
                            && unsafe { WaitForSingleObject(watched.as_raw_handle(), 0) }
                                == WAIT_TIMEOUT
                        {
                            history.record();
                            return;
                        }
                        let delay = if began.elapsed().as_secs() < 30 {
                            250
                        } else {
                            1500
                        };
                        if unsafe { WaitForSingleObject(watched.as_raw_handle(), delay) }
                            != WAIT_TIMEOUT
                        {
                            return;
                        }
                    }
                });
        }
        if let Some(trace) = crate::startup::Trace::inherit() {
            let watched = process.clone();
            let _ = std::thread::Builder::new()
                .name("pot-first-activity".into())
                .spawn(move || {
                    while !trace.expired()
                        && unsafe { WaitForSingleObject(watched.as_raw_handle(), 50) }
                            == WAIT_TIMEOUT
                    {
                        if crate::player_metrics::pot_first_activity(pid) {
                            trace.mark("pot_activity");
                            break;
                        }
                    }
                });
        }
        if let Ok(url) = std::env::var(RESUME_RELAY) {
            let bound = process.clone();
            let _ = std::thread::Builder::new()
                .name("pot-resume-watch".into())
                .spawn(move || resume_worker(bound, pid, url));
        }
        let mut msg = MSG::default();
        unsafe { PeekMessageW(&mut msg, ptr::null_mut(), 0, 0, 0) }; // create the thread queue
        let hook = unsafe {
            SetWinEventHook(
                EVENT_SYSTEM_FOREGROUND,
                EVENT_SYSTEM_FOREGROUND,
                ptr::null_mut(),
                Some(focus_changed),
                0,
                0,
                WINEVENT_OUTOFCONTEXT,
            )
        };
        let mut bound: HWND = ptr::null_mut();
        let mut id: i32 = 1;
        let mut result = Ok(());
        while unsafe { WaitForSingleObject(handle, 0) } == WAIT_TIMEOUT {
            let target = foreground_player(pid);
            if !bound.is_null() && bound != target {
                unsafe { UnregisterHotKey(ptr::null_mut(), id) };
                bound = ptr::null_mut();
                // A queued event from an earlier registration cannot dispatch after focus returns.
                id = id % 0xbfff + 1;
            }
            if bound.is_null()
                && !target.is_null()
                && unsafe { RegisterHotKey(ptr::null_mut(), id, MOD_CONTROL | MOD_NOREPEAT, VK_R) }
                    != 0
            {
                bound = target;
            }
            let mut focus_updated = false;
            while unsafe { PeekMessageW(&mut msg, ptr::null_mut(), 0, 0, PM_REMOVE) } != 0 {
                if msg.message == WM_APP {
                    focus_updated = true;
                }
                if msg.message == WM_HOTKEY
                    && msg.wParam == id as usize
                    && !bound.is_null()
                    && foreground_player(pid) == bound
                {
                    unsafe { PostMessageW(bound, WM_COMMAND, REOPEN_FILE, 0) };
                }
            }
            if focus_updated {
                continue;
            }
            // Retry after a competing registration is released. Normally the thread
            // sleeps until a foreground-change notification, a hotkey, or player exit.
            let retry = if hook.is_null() || bound != target {
                50
            } else {
                INFINITE
            };
            match unsafe {
                MsgWaitForMultipleObjectsEx(1, &handle, retry, QS_ALLINPUT, MWMO_INPUTAVAILABLE)
            } {
                WAIT_OBJECT_0 => break,
                WAIT_FAILED => {
                    result = Err(io::Error::last_os_error().into());
                    break;
                }
                _ => (),
            }
        }
        if !bound.is_null() {
            unsafe { UnregisterHotKey(ptr::null_mut(), id) };
        }
        if !hook.is_null() {
            unsafe { UnhookWinEvent(hook) };
        }
        result
    }
}
