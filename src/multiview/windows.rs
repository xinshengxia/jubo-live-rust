//! Only tile visible normal mpv windows on this virtual desktop. No input
//! simulation, foreground change, taskbar overlap or system volume controls.
use super::*;
use std::ptr::null_mut;
use windows_sys::Win32::Foundation::{HWND, LPARAM, RECT};
use windows_sys::Win32::Graphics::Gdi::{
    GetMonitorInfoW, MONITOR_DEFAULTTONEAREST, MONITORINFO, MonitorFromWindow,
};
use windows_sys::Win32::UI::WindowsAndMessaging::{
    EnumWindows, GetClassNameW, GetWindowRect, GetWindowThreadProcessId, IsIconic, IsWindowVisible,
    IsZoomed, SWP_ASYNCWINDOWPOS, SWP_NOACTIVATE, SWP_NOOWNERZORDER, SWP_NOZORDER, SetWindowPos,
};

fn work_area(hwnd: HWND, pid: u32) -> Option<[i32; 4]> {
    let mut owner = 0;
    let mut class = [0u16; 64];
    let mut rect = RECT::default();
    let mut info = MONITORINFO {
        cbSize: size_of::<MONITORINFO>() as u32,
        ..Default::default()
    };
    // SAFETY: window handles are borrowed, PID is checked again before a
    // move, and each Win32 output buffer is sized for the documented value.
    unsafe {
        if hwnd.is_null()
            || GetWindowThreadProcessId(hwnd, &mut owner) == 0
            || owner != pid
            || IsWindowVisible(hwnd) == 0
            || IsIconic(hwnd) != 0
            || IsZoomed(hwnd) != 0
            || GetClassNameW(hwnd, class.as_mut_ptr(), class.len() as i32) != 3
            || class[..3] != [b'm' as u16, b'p' as u16, b'v' as u16]
            || GetWindowRect(hwnd, &mut rect) == 0
            || crate::overlay::window_cloaked(hwnd) == Some(true)
        {
            return None;
        }
        let monitor = MonitorFromWindow(hwnd, MONITOR_DEFAULTTONEAREST);
        if monitor.is_null() || GetMonitorInfoW(monitor, &mut info) == 0 {
            return None;
        }
    }
    let full = info.rcMonitor;
    if rect.left <= full.left
        && rect.top <= full.top
        && rect.right >= full.right
        && rect.bottom >= full.bottom
    {
        return None;
    }
    let work = info.rcWork;
    Some([
        work.left,
        work.top,
        work.right - work.left,
        work.bottom - work.top,
    ])
}

fn find(pid: u32) -> Option<HWND> {
    struct Search {
        pid: u32,
        result: HWND,
    }
    unsafe extern "system" fn visit(hwnd: HWND, param: LPARAM) -> i32 {
        // SAFETY: EnumWindows is synchronous and receives a live Search.
        let search = unsafe { &mut *(param as *mut Search) };
        if work_area(hwnd, search.pid).is_some() {
            search.result = hwnd;
            return 0;
        }
        1
    }
    let mut search = Search {
        pid,
        result: null_mut(),
    };
    unsafe { EnumWindows(Some(visit), (&mut search as *mut Search) as LPARAM) };
    (!search.result.is_null()).then_some(search.result)
}

pub(crate) fn arrange(sessions: &SessionManager, rows: &[SessionSnapshot], layout: u8) -> usize {
    let mut seen = BTreeSet::new();
    let windows: Vec<_> = rows
        .iter()
        .filter_map(|row| {
            let (_, pid, gen_id) = owned(sessions, row)?;
            let hwnd = find(pid)?;
            seen.insert(pid).then_some((row, pid, hwnd, gen_id))
        })
        .take(usize::from(layout))
        .collect();
    if windows.len() < 2 {
        return 0;
    }
    let Some(area) = work_area(windows[0].2, windows[0].1) else {
        return 0;
    };
    let mut moved = 0;
    for (index, (row, pid, hwnd, gen_id)) in windows.into_iter().enumerate() {
        let Some([x, y, w, h]) = cell(area, layout, index) else {
            continue;
        };
        if owned(sessions, row).is_some_and(|(_, current, g)| current == pid && g == gen_id)
            && work_area(hwnd, pid).is_some()
        {
            let flags = SWP_ASYNCWINDOWPOS | SWP_NOACTIVATE | SWP_NOZORDER | SWP_NOOWNERZORDER;
            // SAFETY: SetWindowPos borrows a revalidated top-level window.
            // SWP_NOZORDER makes the null insert-after value irrelevant.
            if unsafe { SetWindowPos(hwnd, null_mut(), x, y, w, h, flags) } != 0 {
                moved += 1;
            }
        }
    }
    moved
}
